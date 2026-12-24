use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

/// Build a command that loads `init` before running Lua code
fn luavisors(code: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_luavisors"));
    cmd.arg(format!("local init = require('init')\n{code}"));
    cmd
}

/// Run Lua code, assert success, and return stdout as string
fn run(code: &str) -> String {
    let output = luavisors(code).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}", stderr);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Run Lua code and return the child and stdout reader
fn launch(code: &str) -> (Child, BufReader<ChildStdout>) {
    let mut process = luavisors(code)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(process.stdout.take().unwrap());
    (process, stdout)
}

/// Read the next line of output
fn read_line(stdout: &mut BufReader<ChildStdout>) -> String {
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    line
}

/// Send a signal to the child process
fn signal(process: &Child, sig: i32) {
    // SAFETY: kill only accepts integers and does not dereference any pointers
    unsafe { libc::kill(process.id() as i32, sig) };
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
    let (mut process, mut stdout) = launch(
        r#"
        local child = init.spawn('sh', '-c', 'trap "exit 7" USR1; echo ready; while :; do sleep 0.1; done')
        print(child:status())
    "#,
    );
    assert_eq!(read_line(&mut stdout), "ready\n");
    signal(&process, libc::SIGUSR1);
    assert_eq!(read_line(&mut stdout), "7\n");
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
    let start = Instant::now();
    let (mut process, mut stdout) = launch(
        r#"
        local child = init.spawn('sh', '-c', 'sleep 30 & echo ready; wait')
        print(child:status())
    "#,
    );
    assert_eq!(read_line(&mut stdout), "ready\n");
    signal(&process, libc::SIGUSR1);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "138\n"); // 128 + SIGUSR1 (10)
    // verify that sleep does not keep stdout open for 30 seconds
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(process.wait().unwrap().success());
}

#[test]
fn test_exec_stdin_null() {
    let mut process = luavisors("assert(init.exec('cat'):stdout() == '')")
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
        let (mut process, mut stdout) = launch(&format!(
            "init.spawn('sh', '-c', 'echo $$; exec sleep 30')
            init.sleep(0.2)
            {end}"
        ));
        let pid: i32 = read_line(&mut stdout).trim().parse().unwrap();
        process.wait().unwrap();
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
fn test_wait_for_children_on_exit() {
    let (mut process, mut stdout) = launch(
        r#"
        init.spawn('sh', '-c', 'trap "sleep 0.5; exit 0" TERM; echo ready; while :; do sleep 0.1; done')
        init.sleep(0.2)
    "#,
    );
    assert_eq!(read_line(&mut stdout), "ready\n");
    let start = Instant::now();
    assert!(process.wait().unwrap().success());
    assert!(start.elapsed() > Duration::from_millis(400));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn test_print_error_before_waiting() {
    let mut process = luavisors(
        r#"
        init.spawn('sh', '-c', 'trap "sleep 0.5; exit 0" TERM; while :; do sleep 0.1; done')
        init.sleep(0.2)
        error('boom')
    "#,
    )
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut line = String::new();
    let mut stderr = BufReader::new(process.stderr.take().unwrap());
    stderr.read_line(&mut line).unwrap();
    assert!(line.contains("boom"), "{line}");
    signal(&process, libc::SIGTERM);
    assert_eq!(process.wait().unwrap().code(), Some(143));
}

#[test]
fn test_every_stops_on_exit() {
    let output = luavisors(
        r#"
        init.every(0.05, function() end)
        init.spawn('sh', '-c', 'trap "sleep 0.3; exit 0" TERM; while :; do sleep 0.1; done')
        init.sleep(0.2)
    "#,
    )
    .output()
    .unwrap();
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
}

#[test]
fn test_exit_on_signal() {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        let (mut process, mut stdout) = launch("print('ready'); io.stdout:flush(); init.sleep(30)");
        assert_eq!(read_line(&mut stdout), "ready\n");
        let start = Instant::now();
        signal(&process, sig);
        assert_eq!(process.wait().unwrap().code(), Some(sig + 128));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn test_exit_after_children() {
    let (mut process, mut stdout) = launch(
        r#"
        init.spawn('sh', '-c', 'trap "sleep 0.5; exit 0" TERM; echo ready; while :; do sleep 0.1; done')
        while pcall(init.exec, 'true') do init.sleep(0.05) end
        print('refused')
        io.stdout:flush()
        init.sleep(30)
    "#,
    );
    assert_eq!(read_line(&mut stdout), "ready\n");
    let start = Instant::now();
    signal(&process, libc::SIGTERM);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    // verify that new processes are refused while shutting down
    assert_eq!(rest, "refused\n");
    assert_eq!(process.wait().unwrap().code(), Some(143));
    assert!(start.elapsed() > Duration::from_millis(400));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn test_exit_after_script_during_shutdown() {
    for end in ["", "init.spawn('true')"] {
        let (mut process, mut stdout) = launch(&format!(
            "init.spawn('sh', '-c', 'trap \"sleep 1; exit 0\" TERM; echo ready; while :; do sleep 0.1; done')
            init.sleep(0.5)
            {end}"
        ));
        assert_eq!(read_line(&mut stdout), "ready\n");
        let start = Instant::now();
        signal(&process, libc::SIGTERM);
        // verify children finish shutting down before the process exits
        assert_eq!(process.wait().unwrap().code(), Some(143));
        assert!(start.elapsed() > Duration::from_millis(800));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
