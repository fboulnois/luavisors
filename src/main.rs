#![deny(unsafe_code)]
#![doc = include_str!("../README.md")]

use mlua::{chunk::AsChunk, prelude::*};

use crate::{
    errors::{AppResult, NotFoundExt},
    init::init,
};

/// Error handling functions
mod errors;
/// Contains the `init` Lua module
mod init;
/// Process management functions
mod process;
/// Zombie reaping and signal forwarding
mod reaper;
/// Unix-specific functions
mod unix;

/// Print usage information
fn help() -> AppResult<()> {
    let path = std::env::current_exe()?;
    let exe = path
        .file_name()
        .ok_or_not_found("invalid program name")?
        .to_str()
        .ok_or_not_found("invalid program name")?;
    println!("Usage: {} [script [args...]]", exe);
    Ok(())
}

/// Lua code or path to Lua script
enum Chunk {
    Code(String),
    Path(std::path::PathBuf),
}

/// Convert Lua chunk to a named source of bytes
impl AsChunk for Chunk {
    fn name(&self) -> Option<String> {
        match self {
            Chunk::Code(_) => Some("=(command line)".to_string()),
            Chunk::Path(path) => path.name(),
        }
    }

    fn source<'a>(&self) -> std::io::Result<std::borrow::Cow<'a, [u8]>>
    where
        Self: 'a,
    {
        match self {
            Chunk::Code(code) => code.source(),
            Chunk::Path(path) => path.source(),
        }
    }
}

/// Convert Lua chunk to a string
impl std::fmt::Display for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Chunk::Code(code) => write!(f, "{code}"),
            Chunk::Path(path) => write!(f, "{}", path.display()),
        }
    }
}

/// Parse command line arguments
fn parse_args(lua: &Lua, args: &[String]) -> AppResult<(Chunk, LuaTable, LuaVariadic<String>)> {
    // check if first argument is a lua script or a code chunk
    let path = std::path::PathBuf::from(&args[1]);
    let chunk = if path.is_file() || args[1].ends_with(".lua") {
        Chunk::Path(path)
    } else {
        Chunk::Code(args[1].clone())
    };
    // index from -1 so the program is `arg[-1]` and the script is `arg[0]`
    let entries = args.iter().enumerate().map(|(i, arg)| {
        let k = i as i32 - 1;
        (k, arg.as_str())
    });
    let table = lua.create_table_from(entries)?;
    let varargs = args[2..].to_vec().into();
    Ok((chunk, table, varargs))
}

/// Create a new Lua state which allows unsafe code
#[allow(unsafe_code)]
fn unsafe_lua() -> Lua {
    // SAFETY: allows use of the luajit ffi and c modules
    unsafe { Lua::unsafe_new() }
}

/// Initialize Lua state with `init` module and `arg` table and run the chunk
async fn lua(args: Vec<String>) -> AppResult<()> {
    let lua = unsafe_lua();
    // add init table to package preload
    let preload = lua
        .globals()
        .get::<LuaTable>("package")?
        .get::<LuaTable>("preload")?;
    preload.set("init", lua.create_async_function(init)?)?;
    // parse command line arguments
    let (chunk, arg, varargs) = parse_args(&lua, &args)?;
    lua.globals().set("arg", arg)?;
    // load and execute the lua script
    lua.load(chunk).call_async::<()>(varargs).await?;
    Ok(())
}

/// Keep runtime alive until all child processes terminate during shutdown
async fn wait_for_shutdown() {
    if reaper::shutting_down() {
        // yield indefinitely until the reaper exits
        std::future::pending::<()>().await;
    }
}

/// Execute the program with command line arguments
fn run(args: Vec<String>) -> AppResult<std::process::ExitCode> {
    tokio::runtime::LocalRuntime::new()?.block_on(async {
        if args.len() > 1 {
            reaper::start()?;
            let result = lua(args).await;
            if let Err(err) = &result {
                eprintln!("{}", err);
            }
            wait_for_shutdown().await;
            reaper::terminate().await;
            if result.is_err() {
                return Ok(std::process::ExitCode::FAILURE);
            }
        } else {
            help()?;
        }
        Ok(std::process::ExitCode::SUCCESS)
    })
}

/// Run a future to completion on a single-threaded Tokio runtime for tests
#[cfg(test)]
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::LocalRuntime::new()
        .unwrap()
        .block_on(future)
}

/// Main program entrypoint
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match run(args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{}", err);
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_as_chunk() {
        let chunk = Chunk::Code(String::from("print('hello world')"));
        assert!(chunk.source().is_ok());
    }

    #[test]
    fn test_as_chunk_err() {
        let chunk = Chunk::Path(std::path::PathBuf::new());
        assert!(chunk.source().is_err());
    }

    #[test]
    fn test_help() {
        help().unwrap();
    }

    #[test]
    fn test_parse_args_path() {
        let lua = Lua::new();
        let script = "test.lua";
        let args = vec!["test".to_string(), script.to_string()];
        let (chunk, table, _varargs) = parse_args(&lua, &args).unwrap();
        let cmd = table.get::<String>(-1).unwrap();
        assert_eq!(chunk.to_string(), script);
        assert_eq!(cmd, "test");
    }

    #[test]
    fn test_parse_args_file() {
        let lua = Lua::new();
        let args = vec!["test".to_string(), "Cargo.toml".to_string()];
        let (chunk, _table, _varargs) = parse_args(&lua, &args).unwrap();
        assert!(matches!(chunk, Chunk::Path(_)));
    }

    #[test]
    fn test_parse_args_code_with_lua_arg() {
        let lua = Lua::new();
        let script = "print(...)";
        let args = vec!["test".to_string(), script.to_string(), "x.lua".to_string()];
        let (chunk, table, varargs) = parse_args(&lua, &args).unwrap();
        let arg = table.get::<String>(1).unwrap();
        assert!(matches!(chunk, Chunk::Code(_)));
        assert_eq!(arg, "x.lua");
        assert_eq!(*varargs, ["x.lua"]);
    }

    #[test]
    fn test_parse_args_code() {
        let lua = Lua::new();
        let script = "print('hello world')";
        let args = vec!["test".to_string(), script.to_string()];
        let (chunk, table, _varargs) = parse_args(&lua, &args).unwrap();
        let cmd = table.get::<String>(-1).unwrap();
        assert_eq!(chunk.to_string(), script);
        assert_eq!(cmd, "test");
    }

    #[test]
    fn test_unsafe_lua() {
        let lua = unsafe_lua();
        assert!(lua.load("assert(require('ffi'))").exec().is_ok());
    }

    #[test]
    fn test_lua_core() {
        crate::block_on(async {
            let code = "function add(a, b) return a + b end; add(1, 2)";
            let args = vec!["test".to_string(), code.to_string()];
            assert!(lua(args).await.is_ok());
        });
    }

    #[test]
    fn test_lua_varargs() {
        crate::block_on(async {
            let code = "local a, b = ...; assert(a == arg[1] and b == arg[2] and b == 'y')";
            let args = vec![
                "test".to_string(),
                code.to_string(),
                "x".to_string(),
                "y".to_string(),
            ];
            assert!(lua(args).await.is_ok());
        });
    }

    #[test]
    fn test_lua_code_error_name() {
        crate::block_on(async {
            let args = vec!["test".to_string(), "error('boom')".to_string()];
            let err = lua(args).await.unwrap_err().to_string();
            assert!(err.contains("(command line):1: boom"));
        });
    }

    #[test]
    fn test_lua_path_error_name() {
        crate::block_on(async {
            let args = vec!["test".to_string(), "Cargo.toml".to_string()];
            let err = lua(args).await.unwrap_err().to_string();
            assert!(err.contains("Cargo.toml:1:"));
        });
    }

    #[test]
    fn test_run_help() {
        let args = vec!["test".to_string()];
        assert!(run(args).is_ok());
    }

    #[test]
    fn test_run_lua() {
        let code = "function add(a, b) return a + b end; add(1, 2)";
        let args = vec!["test".to_string(), code.to_string()];
        assert!(run(args).is_ok());
    }
}
