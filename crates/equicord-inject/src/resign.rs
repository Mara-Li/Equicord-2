// Opt-in Windows re-signing. The DependentLoadFlags patch breaks Discord's Authenticode signature,
// so the elevated DiscordSystemHelper rejects the client and global keybinds fail. Re-signing the
// patched exe with a machine-trusted CN="Discord Inc." cert makes the helper accept it again.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RECORD: &str = "equicord-resign.bak";
const TAG: &[u8; 4] = b"EQS1";
const PE32_PLUS: u16 = 0x20B;
const HEADERS_BYTES: usize = 0x2000;
const CHECKSUM: usize = 64;
const SECURITY_ENTRY: usize = 112 + 4 * 8;
const MAX_CERT_TABLE: u64 = 16 << 20;

const SIGN_SCRIPT: &str = r#"param([string]$Exe)
$ErrorActionPreference = 'Stop'
$filter = { $_.Subject -like '*CN=Discord Inc.*' -and $_.Subject -like '*OU=Equicord Resign*' }
$cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object $filter | Select-Object -First 1
if (-not $cert) {
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Discord Inc., OU=Equicord Resign' -FriendlyName 'Equicord Discord Inc. signing' -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(10) -KeyExportPolicy NonExportable
}
$sig = Set-AuthenticodeSignature -FilePath $Exe -Certificate $cert
if (-not $sig.SignerCertificate) { throw $sig.StatusMessage }
$root = Get-ChildItem Cert:\LocalMachine\Root | Where-Object $filter
if (-not $root) {
    $cer = Join-Path $env:TEMP ('equicord-resign-' + $PID + '.cer')
    Export-Certificate -Cert $cert -FilePath $cer -Type CERT | Out-Null
    try {
        $import = "Import-Certificate -FilePath '$cer' -CertStoreLocation Cert:\LocalMachine\Root | Out-Null"
        $p = Start-Process powershell -Verb RunAs -Wait -PassThru -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command',$import
        if ($p.ExitCode -ne 0) { throw 'administrator approval was denied' }
    } finally {
        Remove-Item $cer -Force -ErrorAction SilentlyContinue
    }
}
"#;

// Signing caches the self-signed cert into the CA store as well, so both get cleaned up.
const UNTRUST_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$filter = { $_.Subject -like '*CN=Discord Inc.*' -and $_.Subject -like '*OU=Equicord Resign*' }
foreach ($store in 'Cert:\CurrentUser\My','Cert:\CurrentUser\CA') {
    foreach ($c in @(Get-ChildItem $store | Where-Object $filter)) { Remove-Item (Join-Path $store $c.Thumbprint) -Force }
}
$root = @('Cert:\LocalMachine\Root','Cert:\LocalMachine\CA' | ForEach-Object { Get-ChildItem $_ | Where-Object $filter })
if ($root) {
    $thumbs = ($root | ForEach-Object { $_.Thumbprint } | Select-Object -Unique) -join ','
    $remove = "foreach (`$x in '$thumbs'.Split(',')) { foreach (`$s in 'Cert:\LocalMachine\Root','Cert:\LocalMachine\CA') { `$i = Join-Path `$s `$x; if (Test-Path `$i) { Remove-Item `$i -Force } } }"
    $p = Start-Process powershell -Verb RunAs -Wait -PassThru -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command',$remove
    if ($p.ExitCode -ne 0) { throw 'administrator approval was denied' }
}
"#;

#[derive(Debug)]
pub enum ResignError {
    NotPe(PathBuf),
    Unsigned(PathBuf),
    CertTableTooLarge(PathBuf),
    Io(PathBuf, io::Error),
    Record(io::Error),
    PowerShell(io::Error),
    Signing(String),
    Untrust(String),
}

impl std::fmt::Display for ResignError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ResignError::NotPe(exe) => write!(f, "could not read the PE signature table in {}", exe.display()),
            ResignError::Unsigned(exe) => write!(f, "{} is not signed, nothing to re-sign", exe.display()),
            ResignError::CertTableTooLarge(exe) => {
                write!(f, "the signature table in {} is larger than expected", exe.display())
            }
            ResignError::Io(exe, err) => write!(f, "could not access {}: {err}", exe.display()),
            ResignError::Record(err) => write!(f, "could not write {RECORD}: {err}"),
            ResignError::PowerShell(err) => write!(f, "could not run PowerShell: {err}"),
            ResignError::Signing(msg) => write!(f, "could not re-sign Discord Phoenix: {msg}"),
            ResignError::Untrust(msg) => write!(f, "could not remove the Equicord certificate: {msg}"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Undone {
    Restored,
    OtherBuild(PathBuf),
    Unreadable,
}

struct PeSig {
    build: u32,
    checksum: u32,
    offset: u32,
    size: u32,
    checksum_at: u64,
    entry_at: u64,
}

struct Saved {
    build: u32,
    checksum: u32,
    offset: u32,
    size: u32,
    tail: Vec<u8>,
}

fn locate(headers: &[u8]) -> Option<PeSig> {
    let u16_at = |at: usize| {
        Some(u16::from_le_bytes(
            headers.get(at..at.checked_add(2)?)?.try_into().ok()?,
        ))
    };
    let u32_at = |at: usize| {
        Some(u32::from_le_bytes(
            headers.get(at..at.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    if !headers.starts_with(b"MZ") {
        return None;
    }
    let pe = usize::try_from(u32_at(0x3C)?).ok()?;
    let optional = pe.checked_add(24)?;
    if headers.get(pe..pe.checked_add(4)?)? != b"PE\0\0" || u16_at(optional)? != PE32_PLUS {
        return None;
    }
    let checksum_at = optional.checked_add(CHECKSUM)?;
    let entry_at = optional.checked_add(SECURITY_ENTRY)?;
    Some(PeSig {
        build: u32_at(pe.checked_add(8)?)?,
        checksum: u32_at(checksum_at)?,
        offset: u32_at(entry_at)?,
        size: u32_at(entry_at.checked_add(4)?)?,
        checksum_at: checksum_at as u64,
        entry_at: entry_at as u64,
    })
}

fn peek_sig(exe: &Path) -> Result<PeSig, ResignError> {
    let mut file = File::open(exe).map_err(|err| ResignError::Io(exe.to_owned(), err))?;
    let mut headers = vec![0u8; HEADERS_BYTES];
    file.read_exact(&mut headers)
        .map_err(|err| ResignError::Io(exe.to_owned(), err))?;
    let sig = locate(&headers).ok_or_else(|| ResignError::NotPe(exe.to_owned()))?;
    if sig.offset == 0 || sig.size == 0 {
        return Err(ResignError::Unsigned(exe.to_owned()));
    }
    Ok(sig)
}

fn read_tail(exe: &Path, sig: &PeSig) -> Result<Vec<u8>, ResignError> {
    let mut file = File::open(exe).map_err(|err| ResignError::Io(exe.to_owned(), err))?;
    let len = file
        .metadata()
        .map_err(|err| ResignError::Io(exe.to_owned(), err))?
        .len();
    let tail_len = len
        .checked_sub(u64::from(sig.offset))
        .filter(|&n| n != 0)
        .ok_or_else(|| ResignError::NotPe(exe.to_owned()))?;
    if tail_len > MAX_CERT_TABLE {
        return Err(ResignError::CertTableTooLarge(exe.to_owned()));
    }
    file.seek(SeekFrom::Start(sig.offset.into()))
        .map_err(|err| ResignError::Io(exe.to_owned(), err))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)
        .map_err(|err| ResignError::Io(exe.to_owned(), err))?;
    Ok(tail)
}

fn save_record(app: &Path, sig: &PeSig, tail: &[u8]) -> io::Result<()> {
    let temp = app.join("equicord-resign.bak.new");
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&temp)?;
    let written = (|| {
        file.write_all(TAG)?;
        file.write_all(&sig.build.to_le_bytes())?;
        file.write_all(&sig.checksum.to_le_bytes())?;
        file.write_all(&sig.offset.to_le_bytes())?;
        file.write_all(&sig.size.to_le_bytes())?;
        file.write_all(&(tail.len() as u32).to_le_bytes())?;
        file.write_all(tail)?;
        file.sync_all()
    })();
    drop(file);
    let written = written.and_then(|()| fs::rename(&temp, app.join(RECORD)));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

fn read_record(bytes: &[u8]) -> Option<Saved> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if !bytes.starts_with(TAG) {
        return None;
    }
    let tail_len = u32_at(20)? as usize;
    if bytes.len() != 24 + tail_len {
        return None;
    }
    Some(Saved {
        build: u32_at(4)?,
        checksum: u32_at(8)?,
        offset: u32_at(12)?,
        size: u32_at(16)?,
        tail: bytes[24..].to_vec(),
    })
}

fn restore_sig(exe: &Path, file: &mut File, saved: &Saved) -> Result<bool, ResignError> {
    let io = |err| ResignError::Io(exe.to_owned(), err);
    let mut headers = vec![0u8; HEADERS_BYTES];
    file.rewind().map_err(io)?;
    file.read_exact(&mut headers).map_err(io)?;
    let now = locate(&headers).ok_or_else(|| ResignError::NotPe(exe.to_owned()))?;
    if now.build != saved.build {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(saved.offset.into())).map_err(io)?;
    file.write_all(&saved.tail).map_err(io)?;
    file.set_len(u64::from(saved.offset) + saved.tail.len() as u64)
        .map_err(io)?;
    file.seek(SeekFrom::Start(now.entry_at)).map_err(io)?;
    file.write_all(&saved.offset.to_le_bytes()).map_err(io)?;
    file.write_all(&saved.size.to_le_bytes()).map_err(io)?;
    file.seek(SeekFrom::Start(now.checksum_at)).map_err(io)?;
    file.write_all(&saved.checksum.to_le_bytes()).map_err(io)?;
    file.sync_all().map_err(io)?;
    Ok(true)
}

fn run(script: &str, exe: Option<&Path>) -> Result<std::process::Output, ResignError> {
    let path = std::env::temp_dir().join(format!("equicord-resign-{}.ps1", std::process::id()));
    fs::write(&path, script).map_err(|err| ResignError::Io(path.clone(), err))?;
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&path);
    if let Some(exe) = exe {
        cmd.arg("-Exe").arg(exe);
    }
    let output = cmd.output();
    let _ = fs::remove_file(&path);
    output.map_err(ResignError::PowerShell)
}

pub fn install(app: &Path, exe: &Path) -> Result<(), ResignError> {
    let sig = peek_sig(exe)?;
    let kept = fs::read(app.join(RECORD))
        .ok()
        .and_then(|bytes| read_record(&bytes))
        .is_some_and(|saved| saved.build == sig.build);
    if !kept {
        let tail = read_tail(exe, &sig)?;
        save_record(app, &sig, &tail).map_err(ResignError::Record)?;
    }
    println!(
        "equicord-inject: re-signing Discord Phoenix. Windows may ask for administrator approval to trust the certificate."
    );
    let output = run(SIGN_SCRIPT, Some(exe))?;
    if !output.status.success() {
        return Err(ResignError::Signing(stderr(&output)));
    }
    println!("equicord-inject: re-signed Discord Phoenix, global keybinds should work.");
    Ok(())
}

pub fn uninstall(app: &Path, exe: &Path, file: &mut File) -> Result<Option<Undone>, ResignError> {
    let bak = app.join(RECORD);
    let bytes = match fs::read(&bak) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ResignError::Record(err)),
    };
    println!("equicord-inject: removing the Equicord certificate. Windows may ask for administrator approval.");
    let output = run(UNTRUST_SCRIPT, None)?;
    if !output.status.success() {
        return Err(ResignError::Untrust(stderr(&output)));
    }
    let undone = match read_record(&bytes) {
        Some(saved) if restore_sig(exe, file, &saved)? => Undone::Restored,
        Some(_) => Undone::OtherBuild(exe.to_owned()),
        None => Undone::Unreadable,
    };
    fs::remove_file(&bak).map_err(ResignError::Record)?;
    Ok(Some(undone))
}

fn stderr(output: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let first = text.lines().map(str::trim).find(|line| !line.is_empty());
    first.unwrap_or("PowerShell reported no detail").to_owned()
}

impl std::fmt::Display for Undone {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Undone::Restored => write!(f, "restored Discord's signature and removed the Equicord certificate"),
            Undone::OtherBuild(exe) => write!(
                f,
                "{} is a different build, left its signature alone, removed the Equicord certificate",
                exe.display()
            ),
            Undone::Unreadable => write!(
                f,
                "the re-sign record was unreadable, left the signature alone, removed the Equicord certificate"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: u32 = 0x1111_2222;
    const CHECKSUM_VALUE: u32 = 0x00AB_CDEF;

    fn pe(build: u32, checksum: u32, cert: &[u8]) -> Vec<u8> {
        let mut exe = vec![0u8; HEADERS_BYTES];
        exe[..2].copy_from_slice(b"MZ");
        exe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        exe[0x80..0x84].copy_from_slice(b"PE\0\0");
        exe[0x88..0x8C].copy_from_slice(&build.to_le_bytes());
        exe[0x98..0x9A].copy_from_slice(&PE32_PLUS.to_le_bytes());
        exe[0xD8..0xDC].copy_from_slice(&checksum.to_le_bytes());
        exe[0x128..0x12C].copy_from_slice(&(HEADERS_BYTES as u32).to_le_bytes());
        exe[0x12C..0x130].copy_from_slice(&(cert.len() as u32).to_le_bytes());
        exe.extend_from_slice(cert);
        exe
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("equicord-resign-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_signature_is_backed_up_and_restored_byte_for_byte() {
        let original = pe(BUILD, CHECKSUM_VALUE, b"the original certificate table");
        let dir = scratch("roundtrip");
        let exe = dir.join("Discord.exe");
        fs::write(&exe, &original).unwrap();

        let sig = peek_sig(&exe).unwrap();
        assert_eq!(
            (sig.build, sig.checksum, sig.offset),
            (BUILD, CHECKSUM_VALUE, HEADERS_BYTES as u32)
        );
        let tail = read_tail(&exe, &sig).unwrap();
        save_record(&dir, &sig, &tail).unwrap();

        let resigned = pe(
            BUILD,
            0x7777_8888,
            b"a different and noticeably longer certificate table",
        );
        fs::write(&exe, &resigned).unwrap();

        let bytes = fs::read(dir.join(RECORD)).unwrap();
        let saved = read_record(&bytes).unwrap();
        let mut file = fs::OpenOptions::new().read(true).write(true).open(&exe).unwrap();
        assert!(restore_sig(&exe, &mut file, &saved).unwrap());
        drop(file);
        assert_eq!(fs::read(&exe).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shorter_original_table_is_restored_over_a_longer_resigned_one() {
        let original = pe(BUILD, CHECKSUM_VALUE, b"short");
        let dir = scratch("shorter");
        let exe = dir.join("Discord.exe");
        fs::write(&exe, &original).unwrap();
        let sig = peek_sig(&exe).unwrap();
        save_record(&dir, &sig, &read_tail(&exe, &sig).unwrap()).unwrap();

        fs::write(
            &exe,
            pe(BUILD, 0, b"a much longer re-signed certificate table than before"),
        )
        .unwrap();
        let saved = read_record(&fs::read(dir.join(RECORD)).unwrap()).unwrap();
        let mut file = fs::OpenOptions::new().read(true).write(true).open(&exe).unwrap();
        assert!(restore_sig(&exe, &mut file, &saved).unwrap());
        drop(file);
        assert_eq!(fs::read(&exe).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_different_build_keeps_its_own_signature() {
        let dir = scratch("other-build");
        let exe = dir.join("Discord.exe");
        fs::write(&exe, pe(BUILD, CHECKSUM_VALUE, b"the original certificate table")).unwrap();
        let sig = peek_sig(&exe).unwrap();
        save_record(&dir, &sig, &read_tail(&exe, &sig).unwrap()).unwrap();

        let updated = pe(BUILD + 1, 0x4444_5555, b"the updated build's own certificate table");
        fs::write(&exe, &updated).unwrap();
        let saved = read_record(&fs::read(dir.join(RECORD)).unwrap()).unwrap();
        let mut file = fs::OpenOptions::new().read(true).write(true).open(&exe).unwrap();
        assert!(!restore_sig(&exe, &mut file, &saved).unwrap());
        drop(file);
        assert_eq!(fs::read(&exe).unwrap(), updated);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unsigned_executable_is_refused() {
        let dir = scratch("unsigned");
        let exe = dir.join("Discord.exe");
        fs::write(&exe, pe(BUILD, CHECKSUM_VALUE, b"")).unwrap();
        assert!(matches!(peek_sig(&exe), Err(ResignError::Unsigned(_))));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_record_reads_back_what_was_written() {
        let dir = scratch("record");
        let sig = PeSig {
            build: BUILD,
            checksum: CHECKSUM_VALUE,
            offset: HEADERS_BYTES as u32,
            size: 7,
            checksum_at: 0xD8,
            entry_at: 0x128,
        };
        save_record(&dir, &sig, b"ABCDEFG").unwrap();
        let saved = read_record(&fs::read(dir.join(RECORD)).unwrap()).unwrap();
        assert_eq!(
            (saved.build, saved.checksum, saved.offset, saved.size, saved.tail),
            (BUILD, CHECKSUM_VALUE, HEADERS_BYTES as u32, 7, b"ABCDEFG".to_vec())
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_truncated_or_tagless_record_is_refused() {
        assert!(read_record(b"junk").is_none());
        let mut bytes = TAG.to_vec();
        bytes.extend([0u8; 20]);
        bytes.extend(9u32.to_le_bytes());
        bytes.extend(b"too short");
        bytes.pop();
        assert!(read_record(&bytes).is_none());
    }

    #[test]
    fn every_outcome_reads_as_the_injector_prints_it() {
        assert_eq!(
            Undone::Restored.to_string(),
            "restored Discord's signature and removed the Equicord certificate"
        );
        assert_eq!(
            Undone::OtherBuild(PathBuf::from("Discord.exe")).to_string(),
            "Discord.exe is a different build, left its signature alone, removed the Equicord certificate"
        );
    }

    struct TestCerts;

    impl Drop for TestCerts {
        fn drop(&mut self) {
            let _ = powershell(
                "foreach ($store in 'Cert:\\CurrentUser\\My','Cert:\\CurrentUser\\CA') { foreach ($c in @(Get-ChildItem $store | Where-Object { $_.Subject -like '*Equicord Resign Test*' })) { Remove-Item (Join-Path $store $c.Thumbprint) -Force -ErrorAction SilentlyContinue } }",
            );
        }
    }

    fn powershell(command: &str) -> bool {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", command])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn sign_with(exe: &Path, subject: &str) -> bool {
        powershell(&format!(
            "$ErrorActionPreference='Stop'; $s='{subject}'; \
             $c = Get-ChildItem Cert:\\CurrentUser\\My | Where-Object {{ $_.Subject -eq $s }} | Select-Object -First 1; \
             if (-not $c) {{ $c = New-SelfSignedCertificate -Type CodeSigningCert -Subject $s -CertStoreLocation Cert:\\CurrentUser\\My -NotAfter (Get-Date).AddYears(1) -KeyExportPolicy NonExportable }}; \
             $sig = Set-AuthenticodeSignature -FilePath '{exe}' -Certificate $c; \
             if (-not $sig.SignerCertificate) {{ throw $sig.StatusMessage }}",
            exe = exe.display()
        ))
    }

    #[test]
    fn a_real_signed_executable_round_trips_through_the_record() {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let source = Path::new(&system).join("System32").join("where.exe");
        if !source.is_file() {
            return;
        }
        let dir = scratch("real");
        let exe = dir.join("Discord.exe");
        fs::copy(&source, &exe).unwrap();
        let _certs = TestCerts;
        let pid = std::process::id();
        if !sign_with(&exe, &format!("CN=Equicord Resign Test A {pid}")) {
            fs::remove_dir_all(&dir).unwrap();
            return;
        }
        let baseline = fs::read(&exe).unwrap();

        let sig = peek_sig(&exe).unwrap();
        let tail = read_tail(&exe, &sig).unwrap();
        assert_eq!(u64::from(sig.offset) + tail.len() as u64, baseline.len() as u64);
        assert_eq!(tail.len(), sig.size as usize);
        save_record(&dir, &sig, &tail).unwrap();

        let long = "x".repeat(200);
        assert!(sign_with(&exe, &format!("CN=Equicord Resign Test B {pid} {long}")));
        assert_ne!(fs::read(&exe).unwrap(), baseline);

        let saved = read_record(&fs::read(dir.join(RECORD)).unwrap()).unwrap();
        let mut file = fs::OpenOptions::new().read(true).write(true).open(&exe).unwrap();
        assert!(restore_sig(&exe, &mut file, &saved).unwrap());
        drop(file);
        assert_eq!(fs::read(&exe).unwrap(), baseline);
        fs::remove_dir_all(&dir).unwrap();
    }
}
