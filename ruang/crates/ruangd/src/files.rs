//! File operations on the host.

use std::{
    fs,
    hash::{DefaultHasher, Hasher},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use ruang_proto::{DirEntry, FileStamp};

const MAX_FILE: u64 = 16 << 20;

/// The text of the error a write is refused with, which the app looks for.
pub const CHANGED: &str = "the file changed on disk";

pub fn list(path: &str) -> Result<Vec<DirEntry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path).with_context(|| path.to_owned())? {
        let entry = entry?;
        entries.push(DirEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            // Following links, so that a linked folder opens as one.
            is_dir: fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()),
        });
    }
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

pub fn read(path: &str) -> Result<(Vec<u8>, FileStamp)> {
    let meta = fs::metadata(path).with_context(|| path.to_owned())?;
    if !meta.is_file() {
        bail!("{path} is not a file");
    }
    if meta.len() > MAX_FILE {
        bail!("{path} is larger than {} MB", MAX_FILE >> 20);
    }
    let data = fs::read(path).with_context(|| path.to_owned())?;
    let stamp = stamp(&data);
    Ok((data, stamp))
}

fn stamp(data: &[u8]) -> FileStamp {
    let mut hasher = DefaultHasher::new();
    hasher.write(data);
    FileStamp { len: data.len() as u64, hash: hasher.finish() }
}

pub fn write(path: &str, data: &[u8], expected: Option<FileStamp>) -> Result<FileStamp> {
    // Write through a link rather than replacing it.
    let target = fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    if let Some(expected) = expected {
        match fs::read(&target) {
            Ok(current) if stamp(&current) == expected => {}
            _ => bail!("{CHANGED}: {path}"),
        }
    }
    replace(&target, data).with_context(|| path.to_owned())?;
    Ok(stamp(data))
}

/// Writes beside the file and renames over it, so that a crash leaves either
/// the old contents or the new.
fn replace(target: &Path, data: &[u8]) -> Result<()> {
    let name = target.file_name().context("not a file name")?.to_string_lossy();
    let temporary = target.with_file_name(format!(".{name}.{}.ruang", std::process::id()));
    let written = (|| {
        let mut file = fs::File::create_new(&temporary)?;
        file.write_all(data)?;
        if let Ok(meta) = fs::metadata(target) {
            file.set_permissions(meta.permissions())?;
        }
        drop(file);
        fs::rename(&temporary, target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        // A folder that takes no new files, or a file held open on Windows.
        fs::write(target, data)?;
    }
    Ok(())
}

pub fn create_file(path: &str) -> Result<()> {
    fs::File::create_new(path).with_context(|| path.to_owned())?;
    Ok(())
}

pub fn create_dir(path: &str) -> Result<()> {
    fs::create_dir(path).with_context(|| path.to_owned())
}

pub fn rename(from: &str, to: &str) -> Result<()> {
    // Renaming replaces an existing file without asking. Changing only the
    // case of a name finds the file itself on Windows, which is fine.
    if fs::symlink_metadata(to).is_ok() && from.to_lowercase() != to.to_lowercase() {
        bail!("{to} already exists");
    }
    fs::rename(from, to).with_context(|| from.to_owned())
}

pub fn trash(path: &str) -> Result<()> {
    trash::delete(path).with_context(|| format!("could not move {path} to the trash"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn lists_folders_first() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.txt", "A.txt"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        fs::create_dir(dir.path().join("z")).unwrap();
        let names: Vec<_> =
            list(&text(dir.path())).unwrap().into_iter().map(|entry| entry.name).collect();
        assert_eq!(names, ["z", "A.txt", "b.txt"]);
    }

    #[test]
    fn refuses_to_overwrite_another_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        fs::write(&path, "one").unwrap();
        let (_, stamp) = read(&text(&path)).unwrap();

        let stamp = write(&text(&path), b"two", Some(stamp)).unwrap();
        fs::write(&path, "2.0").unwrap();
        let error = write(&text(&path), b"three", Some(stamp)).unwrap_err();
        assert!(error.to_string().contains(CHANGED));
        assert_eq!(fs::read_to_string(&path).unwrap(), "2.0");

        write(&text(&path), b"three", None).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "three");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "a temporary file is left");
    }

    #[test]
    fn never_replaces_when_renaming_or_creating() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename(&text(&a), &text(&b)).is_err());
        assert!(create_file(&text(&b)).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        rename(&text(&a), &text(&dir.path().join("c"))).unwrap();
        assert!(!a.exists());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let (script, link) = (dir.path().join("run.sh"), dir.path().join("link"));
        fs::write(&script, "").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&script, &link).unwrap();
        write(&text(&link), b"echo", None).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o755);
    }
}
