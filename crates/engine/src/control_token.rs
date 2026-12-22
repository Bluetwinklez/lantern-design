//! Per-user credentials for the opt-in desktop control port.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

fn path(port: u16) -> io::Result<PathBuf> {
    // Keep credentials in the user profile even for portable and isolated settings.
    let root = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).map(|dir| dir.join("Lantern Design"))
    } else {
        crate::recovery::default_dir().and_then(|dir| dir.parent().map(Path::to_path_buf))
    };
    let root = root.filter(|dir| dir.is_absolute()).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user profile for control credentials"))?;
    Ok(root.join("control").join(format!("{port}.token")))
}

/// Replace the token for a port already bound by this server. The staged file
/// is private before it contains a credential or becomes discoverable by clients.
pub fn publish(port: u16) -> io::Result<String> {
    let dest = path(port)?;
    let dir = dest.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let stage = tempfile::tempdir_in(dir)?;
    let file = stage.path().join("token");
    create_private(&file)?;
    let token = read_file(&file)?;
    fs::rename(&file, &dest)?;
    PUBLISHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(dest);
    Ok(token)
}

/// The token files this process published, so a normal quit can take them away.
static PUBLISHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Remove the token files this process published (the control port is closed when it quits, so
/// they would only be left behind). Anything else in the folder is not touched.
pub fn remove_published() {
    let files = std::mem::take(&mut *PUBLISHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    for file in files {
        remove_token_file(&file);
    }
}

fn remove_token_file(file: &Path) {
    // A token file only: never a folder or a link someone put there.
    if fs::symlink_metadata(file).is_ok_and(|m| m.is_file()) {
        let _ = fs::remove_file(file);
    }
}

/// Load the credential for a local control port.
pub fn read(port: u16) -> io::Result<String> {
    read_file(&path(port)?)
}

fn read_file(path: &Path) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() != 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid control token file"));
    }
    let mut token = String::new();
    File::open(path)?.take(65).read_to_string(&mut token)?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid control token file"));
    }
    Ok(token)
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut bytes = [0_u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(token.as_bytes())
}

#[cfg(windows)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;

    // Windows PowerShell exposes the system RNG and creates the file with an explicit DACL.
    // Pass the path as environment data and keep the credential out of argv and stdout.
    const CREATE_TOKEN: &str = r#"
$ErrorActionPreference = 'Stop'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = New-Object Security.AccessControl.FileSecurity
$acl.SetAccessRuleProtection($true, $false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, 'FullControl', 'Allow'))
$bytes = New-Object byte[] 32
$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
$token = [Text.Encoding]::ASCII.GetBytes([BitConverter]::ToString($bytes).Replace('-', '').ToLowerInvariant())
$file = [IO.FileStream]::new($env:LANTERN_CONTROL_TOKEN_STAGE, 'CreateNew', 'FullControl', 'None', 4096, 'None', $acl)
try { $file.Write($token, 0, $token.Length) } finally { $file.Dispose() }
"#;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system_root = std::env::var_os("SystemRoot").map(PathBuf::from).filter(|dir| dir.is_absolute()).ok_or(io::ErrorKind::NotFound)?;
    let output = std::process::Command::new(system_root.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", CREATE_TOKEN])
        .env("LANTERN_CONTROL_TOKEN_STAGE", path)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("could not create a private control token file"));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn create_private(_path: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_quit_removes_the_token_file_and_only_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("7979.token");
        std::fs::write(&file, "x").unwrap();
        super::remove_token_file(&file);
        assert!(!file.exists());
        let sub = dir.path().join("8000.token");
        std::fs::create_dir(&sub).unwrap();
        super::remove_token_file(&sub);
        assert!(sub.is_dir());
        super::remove_token_file(&dir.path().join("none.token"));
    }
}
