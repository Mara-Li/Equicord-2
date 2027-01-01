use std::fs::File;
use std::io::{self, Seek};
use std::process::{Command, Stdio};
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

pub(crate) fn run(command: &mut Command, mut input: File, seconds: u64) -> io::Result<File> {
    input.rewind()?;
    let mut output = temporary_file()?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .env_remove("LD_PRELOAD")
        .env_remove("DYLD_INSERT_LIBRARIES")
        .stdin(input)
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(status.to_string()));
            }
            output.rewind()?;
            return Ok(output);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
