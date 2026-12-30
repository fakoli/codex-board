//! Per-checkout session identity and collision-free code reservations.
use crate::{files, journal::existing_private_dir};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    ffi::OsStr,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

const MAX_CODE_ATTEMPTS: u32 = 32;

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn thread_value(raw: &OsStr) -> Result<String> {
    let bytes = raw.as_bytes();
    ensure!(
        !bytes.is_empty() && bytes.len() <= 128 && bytes.iter().all(u8::is_ascii_graphic),
        "Invalid CODEX_THREAD_ID"
    );
    Ok(files::digest(bytes))
}

pub(super) fn thread_key() -> Result<Option<String>> {
    std::env::var_os("CODEX_THREAD_ID")
        .as_deref()
        .map(thread_value)
        .transpose()
}

pub(super) fn pointer(parent: &Path, key: Option<&str>) -> Result<PathBuf> {
    match key {
        None => Ok(parent.join("current.json")),
        Some(key) => {
            ensure!(is_lower_hex(key, 64), "Invalid session key");
            Ok(parent.join(format!("current-{key}.json")))
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    pub(super) key: String,
    pub(super) code: String,
}

fn code_for(key: &str, counter: u32) -> String {
    if counter == 0 {
        key[..10].to_owned()
    } else {
        files::digest(format!("{key}:{counter}").as_bytes())[..10].to_owned()
    }
}

fn read_owner(dir: &Path, code: &str) -> Result<String> {
    let path = dir.join(format!("{code}.json"));
    let owner = files::read_json(&path)?;
    let info = path.symlink_metadata()?;
    // The enclosing directory is already restricted to the current user.
    ensure!(
        info.mode() & 0o777 == 0o600 && info.uid() == dir.metadata()?.uid(),
        "Expected an owner-private session reservation"
    );
    let key = owner.as_str().unwrap_or_default();
    ensure!(is_lower_hex(key, 64), "Invalid session reservation");
    Ok(key.into())
}

impl Session {
    // The checkout start lock serializes reservations. Never recycle another thread's code.
    pub(super) fn allocate(parent: &Path, key: String) -> Result<Self> {
        ensure!(is_lower_hex(&key, 64), "Invalid session key");
        let dir = files::private_dir(&parent.join("codes"))?;
        for counter in 0..MAX_CODE_ATTEMPTS {
            let code = code_for(&key, counter);
            let path = dir.join(format!("{code}.json"));
            if path.try_exists()? {
                if read_owner(&dir, &code)? == key {
                    return Ok(Self { key, code });
                }
                continue;
            }
            files::write_new(&path, &json!(key))?;
            return Ok(Self { key, code });
        }
        bail!("Session codes exhausted")
    }

    pub(super) fn validate(&self, parent: &Path) -> Result<()> {
        ensure!(is_lower_hex(&self.key, 64), "Invalid session key");
        ensure!(is_lower_hex(&self.code, 10), "Invalid session code");
        let dir = parent.join("codes");
        existing_private_dir(&dir)?;
        ensure!(
            read_owner(&dir, &self.code)? == self.key,
            "Session reservation does not match"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn thread_ids_are_opaque_ascii_and_not_echoed() {
        assert_eq!(
            thread_value(OsStr::new("opaque-ID_123")).unwrap(),
            files::digest(b"opaque-ID_123")
        );
        assert_eq!(
            thread_value(OsStr::new(&"a".repeat(128))).unwrap(),
            files::digest(&[b'a'; 128])
        );
        for bad in ["", " ", "a b", "a\tb", &"a".repeat(129)] {
            let error = thread_value(OsStr::new(bad)).unwrap_err();
            assert_eq!(error.to_string(), "Invalid CODEX_THREAD_ID");
        }
        let error = thread_value(OsStr::from_bytes(b"\xff\xfe")).unwrap_err();
        assert_eq!(error.to_string(), "Invalid CODEX_THREAD_ID");
    }

    #[test]
    fn collision_preserves_both_owners_across_reopens() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let registry = tmp.path().canonicalize()?;
        let parent = files::private_dir(&registry.join("parent"))?;
        let first = Session::allocate(&parent, format!("0123456789{}", "a".repeat(54)))?;
        let second = Session::allocate(&parent, format!("0123456789{}", "b".repeat(54)))?;
        assert_eq!(first.code, "0123456789");
        assert_ne!(first.code, second.code);
        assert_eq!(second.code, code_for(&second.key, 1));
        for session in [first, second] {
            session.validate(&parent)?;
            assert_eq!(
                Session::allocate(&parent, session.key.clone())?.code,
                session.code
            );
            let path = parent.join(format!("codes/{}.json", session.code));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
            assert!(session.validate(&parent).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    #[test]
    fn allocation_stops_after_bounded_conflicts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let parent = tmp.path().canonicalize()?;
        let codes = files::private_dir(&parent.join("codes"))?;
        let key = "0".repeat(64);
        for counter in 0..MAX_CODE_ATTEMPTS {
            let path = codes.join(format!("{}.json", code_for(&key, counter)));
            files::write_new(&path, &json!("f".repeat(64)))?;
        }
        assert!(Session::allocate(&parent, key).is_err());
        assert!(pointer(&parent, Some("../bad")).is_err());
        Ok(())
    }
}
