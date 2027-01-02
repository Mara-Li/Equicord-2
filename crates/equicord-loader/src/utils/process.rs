use std::fs::File;
use std::io::{self, Seek};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) fn temporary_file() -> io::Result<File> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
    let path = std::env::temp_dir().join(format!("equicord-{:032x}", u128::from_le_bytes(random)));
    let mut options = File::options();
    options.create_new(true).read(true).write(true);
    #[cfg(windows)]
    {
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, FILE_FLAG_DELETE_ON_CLOSE);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let spool = options.open(&path)?;
    #[cfg(unix)]
    std::fs::remove_file(path)?;
    Ok(spool)
}

pub(crate) fn run(command: &mut Command, input: File, seconds: u64) -> io::Result<File> {
    run_until(command, input, seconds, || false)
}

pub(crate) fn run_until(
    command: &mut Command,
    input: File,
    seconds: u64,
    mut cancelled: impl FnMut() -> bool,
) -> io::Result<File> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut output = temporary_file()?;
    let child = spawn(command, input, output.try_clone()?.into())?;
    wait_until(child, seconds, cancelled)?;
    output.rewind()?;
    Ok(output)
}

pub(crate) fn spawn(command: &mut Command, mut input: File, stdout: Stdio) -> io::Result<Child> {
    input.rewind()?;
    spawn_with(command, input.into(), stdout, Stdio::null())
}

pub(crate) fn spawn_with(command: &mut Command, input: Stdio, stdout: Stdio, stderr: Stdio) -> io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .env_remove("LD_PRELOAD")
        .env_remove("DYLD_INSERT_LIBRARIES")
        .stdin(input)
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
}

pub(crate) fn wait_until(mut child: Child, seconds: u64, mut cancelled: impl FnMut() -> bool) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(status.to_string()));
            }
            return Ok(());
        }
        let stopped = cancelled();
        if stopped || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if stopped {
                io::ErrorKind::Interrupted
            } else {
                io::ErrorKind::TimedOut
            }
            .into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn cancellation_stops_only_the_spawned_process() {
    const CHILD: &str = "EQUICORD_TEST_WAIT_FOR_CANCEL";
    if std::env::var_os(CHILD).is_some() {
        std::thread::sleep(Duration::from_secs(5));
        return;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env(CHILD, "1")
        .arg("cancellation_stops_only_the_spawned_process");
    let mut polls = 0;
    let error = run_until(&mut command, temporary_file().unwrap(), 3, || {
        polls += 1;
        polls == 3
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(polls, 3);
}
