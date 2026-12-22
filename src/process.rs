use std::{
    cell::RefCell,
    collections::VecDeque,
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    rc::Rc,
};

use mlua::prelude::*;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    net::unix::pipe,
    task::JoinHandle,
};

use crate::reaper;

/// Maximum number of bytes kept from each child process stream
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Convert Lua command arguments to a flat vector of strings
fn lua_args(args: LuaMultiValue) -> LuaResult<Vec<String>> {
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
    Ok(vargs)
}

/// Spawn a new process, optionally capturing its output
fn spawn_child(program: &str, args: &[String], capture: bool) -> LuaResult<Child> {
    if reaper::shutting_down() {
        return Err(LuaError::runtime(
            "cannot start a process while shutting down",
        ));
    }
    let mut cmd = Command::new(program);
    cmd.args(args).process_group(0).stdin(Stdio::null());
    if capture {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    Ok(cmd.spawn()?)
}

/// Convert a process stream into an asynchronous pipe
fn stream_to_pipe(stream: Option<impl Into<OwnedFd>>) -> std::io::Result<Option<pipe::Receiver>> {
    stream
        .map(|stream| pipe::Receiver::from_owned_fd(stream.into()))
        .transpose()
}

/// Spawn a task to read from a stream
async fn spawn_stream_task(
    stream: Option<impl AsyncRead + Unpin + 'static>,
) -> Rc<RefCell<Option<JoinHandle<std::io::Result<Vec<u8>>>>>> {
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
    Rc::new(RefCell::new(task))
}

/// Read a stream into a Lua string
async fn read_stream_task(
    lua: Lua,
    task: Rc<RefCell<Option<JoinHandle<std::io::Result<Vec<u8>>>>>>,
) -> LuaResult<Result<LuaString, String>> {
    // return an empty string if the stream has already been read
    let Some(task) = task.borrow_mut().take() else {
        return Ok(Ok(lua.create_string("")?));
    };
    match task.await {
        Ok(Ok(data)) => Ok(Ok(lua.create_string(&data)?)),
        Ok(Err(err)) => Ok(Err(err.to_string())),
        Err(err) => Ok(Err(err.to_string())),
    }
}

/// Create a Lua table to manage a child process
fn child_table(lua: &Lua, child: &Child) -> LuaResult<LuaTable> {
    let pid = child.id() as i32;

    // register before yielding to avoid missing the exit code
    let status = reaper::register(pid);

    let result = lua.create_table()?;

    // pid
    result.set(
        "pid",
        lua.create_async_function(move |_, ()| async move { Ok(pid) })?,
    )?;

    // status
    result.set(
        "status",
        lua.create_async_function(move |_, ()| {
            let mut status = status.clone();
            async move {
                let code = status
                    .wait_for(Option::is_some)
                    .await
                    .map_err(LuaError::external)?;
                code.ok_or(LuaError::runtime("failed to get status code"))
            }
        })?,
    )?;

    // kill
    result.set(
        "kill",
        lua.create_async_function(move |_, ()| async move {
            reaper::signal_child(pid, libc::SIGKILL)
                .await
                .map_err(LuaError::runtime)?;
            Ok(libc::SIGKILL)
        })?,
    )?;

    Ok(result)
}

/// Asynchronously spawn a command in Lua without capturing its output
pub async fn spawn(lua: Lua, (cmd, args): (String, LuaMultiValue)) -> LuaResult<LuaTable> {
    let child = spawn_child(&cmd, &lua_args(args)?, false)?;

    child_table(&lua, &child)
}

/// Asynchronously execute a command in Lua and capture its output
pub async fn exec(lua: Lua, (cmd, args): (String, LuaMultiValue)) -> LuaResult<LuaTable> {
    let mut child = spawn_child(&cmd, &lua_args(args)?, true)?;

    let result = child_table(&lua, &child)?;

    let stdout = spawn_stream_task(stream_to_pipe(child.stdout.take())?).await;
    let stderr = spawn_stream_task(stream_to_pipe(child.stderr.take())?).await;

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
    fn test_lua_args() {
        let lua = Lua::new();
        let args = lua.load("return 'a', 1").eval::<LuaMultiValue>().unwrap();
        assert_eq!(lua_args(args).unwrap(), ["a", "1"]);
    }

    #[test]
    fn test_lua_args_with_table() {
        let lua = Lua::new();
        let args = lua
            .load("return 'a', { 'b', 2 }")
            .eval::<LuaMultiValue>()
            .unwrap();
        assert_eq!(lua_args(args).unwrap(), ["a", "b", "2"]);
    }

    #[test]
    fn test_spawn_stream_task_none() {
        crate::block_on(async {
            let lua = Lua::new();
            let task = spawn_stream_task(None::<tokio::io::Empty>).await;
            let data = read_stream_task(lua.clone(), task).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }

    #[test]
    fn test_spawn_stream_task_max_output() {
        crate::block_on(async {
            let input: Vec<u8> = (0..MAX_OUTPUT_BYTES + 1000).map(|i| i as u8).collect();
            let task = spawn_stream_task(Some(std::io::Cursor::new(input.clone()))).await;
            let data = task.take().unwrap().await.unwrap().unwrap();
            assert_eq!(data, input[1000..]);
        });
    }

    #[test]
    fn test_read_stream_none() {
        crate::block_on(async {
            let lua = Lua::new();
            let none = Rc::new(RefCell::new(None));
            let data = read_stream_task(lua.clone(), none).await.unwrap();
            assert_eq!(data.unwrap(), "");
        });
    }
}
