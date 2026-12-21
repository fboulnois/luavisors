use std::{ffi::OsStr, os::unix::process::ExitStatusExt, sync::Arc};

use async_signal::Signal;
use mlua::prelude::*;
use smol::{
    io::AsyncReadExt,
    lock::{Mutex, RwLock},
    process::{Child, Stdio},
    stream::StreamExt,
};

use crate::{errors::AppResult, unix};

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

/// Spawn a new process asynchronously
async fn spawn<S, I>(program: S, args: I) -> std::io::Result<Child>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
{
    let mut cmd = smol::process::Command::new(&program);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.spawn()
}

/// Spawn a new process from Lua
async fn lua_spawn(_lua: &Lua, cmd: String, args: LuaMultiValue) -> LuaResult<Child> {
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
    Ok(spawn(cmd, vargs).await?)
}

/// Spawn a task to read from a stream
async fn spawn_stream_task(
    stream: Option<impl AsyncReadExt + Unpin + Send + 'static>,
) -> Arc<Mutex<Option<smol::Task<std::io::Result<Vec<u8>>>>>> {
    let task = stream.map(|mut stream| {
        smol::spawn(async move {
            let mut data = Vec::new();
            stream.read_to_end(&mut data).await?;
            Ok(data)
        })
    });
    Arc::new(Mutex::new(task))
}

/// Read a stream into a Lua string
async fn read_stream_task(
    lua: Lua,
    task: Arc<Mutex<Option<smol::Task<std::io::Result<Vec<u8>>>>>>,
) -> LuaResult<Result<LuaString, String>> {
    // return an empty string if the stream has already been read
    let Some(task) = task.lock().await.take() else {
        return Ok(Ok(lua.create_string("")?));
    };
    match task.await {
        Ok(data) => Ok(Ok(lua.create_string(&data)?)),
        Err(err) => Ok(Err(err.to_string())),
    }
}

/// Asynchronously execute a command in Lua
pub async fn exec(lua: Lua, (cmd, args): (String, LuaMultiValue)) -> LuaResult<LuaTable> {
    let mut child = lua_spawn(&lua, cmd, args).await?;

    let stdout = spawn_stream_task(child.stdout.take()).await;
    let stderr = spawn_stream_task(child.stderr.take()).await;

    let child = Arc::new(RwLock::new(child));

    smol::spawn(forward_signals(child.clone())).detach();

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spawn_stream_task_none() {
        smol::block_on(async {
            let lua = Lua::new();
            let task = spawn_stream_task(None::<smol::io::Empty>).await;
            let data = read_stream_task(lua.clone(), task).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }

    #[test]
    fn test_read_stream_none() {
        smol::block_on(async {
            let lua = Lua::new();
            let none = Arc::new(Mutex::new(None));
            let data = read_stream_task(lua.clone(), none).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }
}
