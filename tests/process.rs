use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Run Lua code with the `init` module using the `luavisors` binary
fn run(code: &str) -> String {
    let code = format!("local init = require('init')\n{}", code);
    let output = Command::new(env!("CARGO_BIN_EXE_luavisors"))
        .arg(code)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}", stderr);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn test_exec_args() {
    run("assert(init.exec('printf', '%s-%s', 'a', 1):stdout() == 'a-1')");
}

#[test]
fn test_exec_args_with_table() {
    run("assert(init.exec('printf', { '%s-%s', 'a', 1 }):stdout() == 'a-1')");
}

#[test]
fn test_exec_err() {
    run("assert(not pcall(init.exec, 'luavisors-does-not-exist'))");
}

#[test]
fn test_exec_pid() {
    run("assert(init.exec('true'):pid() > 0)");
}

#[test]
fn test_exec_status() {
    run("assert(init.exec('sh', '-c', 'exit 3'):status() == 3)");
}

#[test]
fn test_exec_status_signal() {
    run("assert(init.exec('sh', '-c', 'kill -TERM $$'):status() == init.signal.SIGTERM + 128)");
}

#[test]
fn test_exec_stdout() {
    run("assert(init.exec('printf', 'out'):stdout() == 'out')");
}

#[test]
fn test_exec_stdout_max_output() {
    run("assert(#init.exec('head', '-c', 2000000, '/dev/zero'):stdout() == 1024 * 1024)");
}

#[test]
fn test_exec_stdout_one_value() {
    run("assert(select('#', init.exec('printf', 'out'):stdout()) == 1)");
}

#[test]
fn test_exec_stdout_twice() {
    run(r#"
        local child = init.exec('printf', 'out')
        assert(child:stdout() == 'out')
        assert(child:stdout() == '')
    "#);
}

#[test]
fn test_exec_stderr() {
    run("assert(init.exec('sh', '-c', 'printf err >&2'):stderr() == 'err')");
}

#[test]
fn test_exec_stderr_empty() {
    run("assert(init.exec('true'):stderr() == '')");
}

#[test]
fn test_exec_kill() {
    run(r#"
        local child = init.exec('sleep', 5)
        assert(child:kill() == init.signal.SIGKILL)
        assert(child:status() == init.signal.SIGKILL + 128)
    "#);
}

#[test]
fn test_spawn_output() {
    let stdout = run("assert(init.spawn('printf', 'out'):status() == 0)");
    assert_eq!(stdout, "out");
}

#[test]
fn test_spawn_no_stdout() {
    run("assert(init.spawn('true').stdout == nil)");
}

#[test]
fn test_every_fixed_schedule() {
    run(r#"
        local count = 0
        init.every(0.1, function() count = count + 1; init.sleep(0.08) end)
        init.sleep(1.05)
        assert(count > 7)
    "#);
}

#[test]
fn test_reap_unregistered_child() {
    run(r#"
        local ffi = require('ffi')
        ffi.cdef('int fork(void); void _exit(int); int kill(int, int);')
        local pid = ffi.C.fork()
        if pid == 0 then ffi.C._exit(0) end
        init.sleep(0.2)
        assert(ffi.C.kill(pid, 0) == -1)
    "#);
}

#[test]
fn test_forward_signal() {
    let code = r#"
        local init = require('init')
        local child = init.spawn('sh', '-c', 'trap "exit 7" USR1; echo ready; while :; do sleep 0.1; done')
        print(child:status())
    "#;
    let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
        .arg(code)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    // SAFETY: the pid belongs to the luavisors process started above
    unsafe { libc::kill(process.id() as i32, libc::SIGUSR1) };
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "7\n");
    assert!(process.wait().unwrap().success());
}

#[test]
fn test_exec_kill_group() {
    let start = Instant::now();
    run(r#"
        local child = init.exec('sh', '-c', 'sleep 30; true')
        init.sleep(0.2)
        child:kill()
        assert(child:stdout() == '')
    "#);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn test_forward_signal_group() {
    let code = r#"
        local init = require('init')
        local child = init.spawn('sh', '-c', 'sleep 30 & echo ready; wait')
        print(child:status())
    "#;
    let start = Instant::now();
    let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
        .arg(code)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    // SAFETY: the pid belongs to the luavisors process started above
    unsafe { libc::kill(process.id() as i32, libc::SIGUSR1) };
    line.clear();
    stdout.read_to_string(&mut line).unwrap();
    assert_eq!(line, "138\n"); // 128 + SIGUSR1 (10)
    // verify that sleep does not keep stdout open for 30 seconds
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(process.wait().unwrap().success());
}

#[test]
fn test_exec_stdin_null() {
    let code = "assert(require('init').exec('cat'):stdout() == '')";
    let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
        .arg(code)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // keep stdin open to verify that `cat` does not block
    let _stdin = process.stdin.take();
    assert!(process.wait().unwrap().success());
}

#[test]
fn test_terminate_children_on_exit() {
    for end in ["", "error('boom')"] {
        let code = format!(
            "local init = require('init')
            init.spawn('sh', '-c', 'echo $$; exec sleep 30')
            init.sleep(0.2)
            {end}"
        );
        let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
            .arg(code)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        process.wait().unwrap();
        let pid: i32 = line.trim().parse().unwrap();
        let stat = format!("/proc/{pid}/stat");
        let start = Instant::now();
        // wait until the child process is gone or becomes a zombie
        while let Ok(stat) = std::fs::read_to_string(&stat) {
            if stat.contains(") Z ") {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn test_exit_on_signal() {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        let code = "print('ready'); io.stdout:flush(); require('init').sleep(30)";
        let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
            .arg(code)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let start = Instant::now();
        // SAFETY: the pid belongs to the luavisors process started above
        unsafe { libc::kill(process.id() as i32, sig) };
        assert_eq!(process.wait().unwrap().code(), Some(sig + 128));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn test_exit_after_children() {
    let code = r#"
        local init = require('init')
        init.spawn('sh', '-c', 'trap "sleep 0.5; exit 0" TERM; echo ready; while :; do sleep 0.1; done')
        while pcall(init.exec, 'true') do init.sleep(0.05) end
        print('refused')
        io.stdout:flush()
        init.sleep(30)
    "#;
    let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
        .arg(code)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let start = Instant::now();
    // SAFETY: the pid belongs to the luavisors process started above
    unsafe { libc::kill(process.id() as i32, libc::SIGTERM) };
    line.clear();
    stdout.read_to_string(&mut line).unwrap();
    // verify that new processes are refused while shutting down
    assert_eq!(line, "refused\n");
    assert_eq!(process.wait().unwrap().code(), Some(143));
    assert!(start.elapsed() > Duration::from_millis(400));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn test_exit_after_script_during_shutdown() {
    for end in ["", "init.spawn('true')"] {
        let code = format!(
            "local init = require('init')
            init.spawn('sh', '-c', 'trap \"sleep 1; exit 0\" TERM; echo ready; while :; do sleep 0.1; done')
            init.sleep(0.5)
            {end}"
        );
        let mut process = Command::new(env!("CARGO_BIN_EXE_luavisors"))
            .arg(code)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        let start = Instant::now();
        // SAFETY: the pid belongs to the luavisors process started above
        unsafe { libc::kill(process.id() as i32, libc::SIGTERM) };
        // verify children finish shutting down before the process exits
        assert_eq!(process.wait().unwrap().code(), Some(143));
        assert!(start.elapsed() > Duration::from_millis(800));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
