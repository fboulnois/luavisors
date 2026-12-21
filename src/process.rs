use std::{collections::VecDeque, ffi::OsStr, os::unix::process::ExitStatusExt, sync::Arc};

use async_signal::Signal;
use mlua::prelude::*;
use smol::{
    io::AsyncReadExt,
    lock::{Mutex, RwLock},
    process::{Child, Stdio},
    stream::StreamExt,
};

use crate::{errors::AppResult, unix};

/// Maximum number of bytes kept from each child process stream
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Forward signals to the child process
async fn forward_signals(child: Arc<RwLock<Child>>) -> AppResult<()> {
    let pid = child.read().await.id() as i32;
    let mut signals = unix::signal_wait().await?;
    while let Some(signal) = signals.next().await {
        let sig = signal? as i32;
        unix::kill(pid, sig).await?;
    }
    Ok(())
}

/// Spawn a new process asynchronously, optionally capturing its output
async fn spawn_child<S, I>(program: S, args: I, capture: bool) -> std::io::Result<Child>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
{
    let mut cmd = smol::process::Command::new(&program);
    cmd.args(args);
    if capture {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    cmd.spawn()
}

/// Spawn a new process from Lua
async fn lua_spawn(
    _lua: &Lua,
    cmd: String,
    args: LuaMultiValue,
    capture: bool,
) -> LuaResult<Child> {
    let mut vargs = Vec::new();
    for arg in args {
        match arg {
            LuaValue::Table(t) => vargs.extend(
                t.sequence_values::<String>()
                    .collect::<LuaResult<Vec<_>>>()?,
            ),
            _ => vargs.push(arg.to_string()?),
        }
    }
    Ok(spawn_child(cmd, vargs, capture).await?)
}

/// Spawn a task to read from a stream
async fn spawn_stream_task(
    stream: Option<impl AsyncReadExt + Unpin + Send + 'static>,
) -> Arc<Mutex<Option<tokio::task::JoinHandle<std::io::Result<Vec<u8>>>>>> {
    let task = stream.map(|mut stream| {
        tokio::task::spawn_local(async move {
            let mut data = VecDeque::new();
            let mut buf = [0; 8192];
            loop {
                let n = stream.read(&mut buf).await?;
                if n == 0 {
                    return Ok(data.into());
                }
                // keep only the last `MAX_OUTPUT_BYTES` bytes
                data.extend(&buf[..n]);
                data.drain(..data.len().saturating_sub(MAX_OUTPUT_BYTES));
            }
        })
    });
    Arc::new(Mutex::new(task))
}

/// Read a stream into a Lua string
async fn read_stream_task(
    lua: Lua,
    task: Arc<Mutex<Option<tokio::task::JoinHandle<std::io::Result<Vec<u8>>>>>>,
) -> LuaResult<Result<LuaString, String>> {
    // return an empty string if the stream has already been read
    let Some(task) = task.lock().await.take() else {
        return Ok(Ok(lua.create_string("")?));
    };
    match task.await {
        Ok(Ok(data)) => Ok(Ok(lua.create_string(&data)?)),
        Ok(Err(err)) => Ok(Err(err.to_string())),
        Err(err) => Ok(Err(err.to_string())),
    }
}

/// Create a Lua table to manage a child process
fn child_table(lua: &Lua, child: Child) -> LuaResult<LuaTable> {
    let child = Arc::new(RwLock::new(child));

    tokio::task::spawn_local(forward_signals(child.clone()));

    let result = lua.create_table()?;

    // pid
    let clone = child.clone();
    result.set(
        "pid",
        lua.create_async_function(move |_, ()| {
            let child = clone.clone();
            async move { Ok(child.read().await.id()) }
        })?,
    )?;

    // status
    let clone = child.clone();
    result.set(
        "status",
        lua.create_async_function(move |_, ()| {
            let child = clone.clone();
            async move {
                let status = child.write().await.status().await?;
                let code = status
                    .code()
                    .or_else(|| status.signal().map(|sig| sig + 128))
                    .ok_or(LuaError::runtime("failed to get status code"))?;
                Ok(code)
            }
        })?,
    )?;

    // kill
    let clone = child.clone();
    result.set(
        "kill",
        lua.create_async_function(move |_, ()| {
            let child = clone.clone();
            async move {
                child.write().await.kill()?;
                Ok(Signal::Kill as i32)
            }
        })?,
    )?;

    Ok(result)
}

/// Asynchronously spawn a command in Lua without capturing its output
pub async fn spawn(lua: Lua, (cmd, args): (String, LuaMultiValue)) -> LuaResult<LuaTable> {
    let child = lua_spawn(&lua, cmd, args, false).await?;

    child_table(&lua, child)
}

/// Asynchronously execute a command in Lua and capture its output
pub async fn exec(lua: Lua, (cmd, args): (String, LuaMultiValue)) -> LuaResult<LuaTable> {
    let mut child = lua_spawn(&lua, cmd, args, true).await?;

    let stdout = spawn_stream_task(child.stdout.take()).await;
    let stderr = spawn_stream_task(child.stderr.take()).await;

    let result = child_table(&lua, child)?;

    // stdout
    result.set(
        "stdout",
        lua.create_async_function(move |lua, ()| {
            let task = stdout.clone();
            async move { read_stream_task(lua, task).await }
        })?,
    )?;

    // stderr
    result.set(
        "stderr",
        lua.create_async_function(move |lua, ()| {
            let task = stderr.clone();
            async move { read_stream_task(lua, task).await }
        })?,
    )?;

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spawn_stream_task_none() {
        crate::block_on(async {
            let lua = Lua::new();
            let task = spawn_stream_task(None::<smol::io::Empty>).await;
            let data = read_stream_task(lua.clone(), task).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }

    #[test]
    fn test_spawn_stream_task_max_output() {
        crate::block_on(async {
            let input: Vec<u8> = (0..MAX_OUTPUT_BYTES + 1000).map(|i| i as u8).collect();
            let task = spawn_stream_task(Some(smol::io::Cursor::new(input.clone()))).await;
            let data = task.lock().await.take().unwrap().await.unwrap().unwrap();
            assert_eq!(data, input[1000..]);
        });
    }

    #[test]
    fn test_read_stream_none() {
        crate::block_on(async {
            let lua = Lua::new();
            let none = Arc::new(Mutex::new(None));
            let data = read_stream_task(lua.clone(), none).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }
}
