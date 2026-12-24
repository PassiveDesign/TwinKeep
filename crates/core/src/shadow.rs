//! Reading files that another program has locked, through a shadow copy.
//!
//! Windows refuses to let a file be read while another program holds it
//! open for itself alone: a mail store, a database, a document being
//! edited. The Volume Shadow Copy Service can freeze a picture of the whole
//! volume, and the file can be read from that picture instead.
//!
//! A shadow copy is only made when a copy actually fails because the file
//! is in use, at most once per volume per run, and it is deleted when the
//! run ends. Making one needs administrator rights, and works for local
//! volumes only, not network shares.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// A shadow copy of one volume.
pub struct Shadow {
    /// What the system calls it, for deleting it afterwards.
    pub id: String,
    /// Where the root of the volume appears inside the shadow copy.
    pub root: PathBuf,
}

/// Something that can make shadow copies. The real one never can on the
/// systems supported here. Tests use a stand-in.
pub trait Provider {
    /// Splits a path into the volume it is on and the path within it.
    /// `None` when the path is not on a volume that can be shadowed.
    fn volume_of(&self, path: &Path) -> Option<(PathBuf, PathBuf)>;
    fn create(&mut self, volume: &Path) -> Result<Shadow, String>;
    fn delete(&mut self, id: &str);
}

/// The shadow copies of one run. Dropping it deletes them.
pub struct Session {
    enabled: bool,
    provider: Box<dyn Provider>,
    is_locked: fn(&io::Error) -> bool,
    /// One attempt per volume: the shadow copy, or why it could not be made.
    volumes: HashMap<PathBuf, Result<Shadow, String>>,
}

impl Session {
    /// A session for a real run. It does nothing unless `enabled`.
    pub fn new(enabled: bool) -> Session {
        Session::with(enabled, Box::new(system::Vss), system::is_locked)
    }

    pub fn with(
        enabled: bool,
        provider: Box<dyn Provider>,
        is_locked: fn(&io::Error) -> bool,
    ) -> Session {
        Session {
            enabled,
            provider,
            is_locked,
            volumes: HashMap::new(),
        }
    }

    /// Whether this failure is one a shadow copy might get past.
    pub fn wants(&self, error: &io::Error) -> bool {
        self.enabled && (self.is_locked)(error)
    }

    /// Where to read `live` from inside a shadow copy of its volume, making
    /// the shadow copy if this run has not yet. The error says why not.
    pub fn path_for(&mut self, live: &Path) -> Result<PathBuf, String> {
        let (volume, rest) = self.provider.volume_of(live).ok_or_else(|| {
            "the file is not on a local drive, and only local drives can be shadow copied"
                .to_string()
        })?;
        let provider = &mut self.provider;
        let shadow = self
            .volumes
            .entry(volume.clone())
            .or_insert_with(|| provider.create(&volume));
        match shadow {
            Ok(shadow) => Ok(shadow.root.join(rest)),
            Err(why) => Err(why.clone()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for shadow in self.volumes.values().flatten() {
            self.provider.delete(&shadow.id);
        }
    }
}

mod system {
    use super::*;

    /// There is no shadow copy service here, so nothing is ever attempted.
    pub struct Vss;

    impl Provider for Vss {
        fn volume_of(&self, _: &Path) -> Option<(PathBuf, PathBuf)> {
            None
        }
        fn create(&mut self, _: &Path) -> Result<Shadow, String> {
            Err("shadow copies are only available on Windows".into())
        }
        fn delete(&mut self, _: &str) {}
    }

    pub fn is_locked(_: &io::Error) -> bool {
        false
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Pretends `live` is a volume whose shadow copy is the folder `frozen`.
    pub struct Fake {
        pub live: PathBuf,
        pub frozen: PathBuf,
        pub log: Arc<Mutex<Vec<String>>>,
        pub fail: bool,
    }

    impl Provider for Fake {
        fn volume_of(&self, path: &Path) -> Option<(PathBuf, PathBuf)> {
            let rest = path.strip_prefix(&self.live).ok()?;
            Some((self.live.clone(), rest.to_path_buf()))
        }
        fn create(&mut self, _: &Path) -> Result<Shadow, String> {
            self.log.lock().unwrap().push("create".into());
            if self.fail {
                return Err("no rights".into());
            }
            Ok(Shadow {
                id: "one".into(),
                root: self.frozen.clone(),
            })
        }
        fn delete(&mut self, id: &str) {
            self.log.lock().unwrap().push(format!("delete {id}"));
        }
    }

    fn always(_: &io::Error) -> bool {
        true
    }

    #[test]
    fn one_shadow_per_volume_made_when_needed_and_deleted_at_the_end() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let fake = |fail| {
            Box::new(Fake {
                live: PathBuf::from("/data"),
                frozen: PathBuf::from("/frozen"),
                log: log.clone(),
                fail,
            })
        };
        let error = io::Error::other("in use");

        let off = Session::with(false, fake(false), always);
        assert!(!off.wants(&error));
        drop(off);
        assert!(
            log.lock().unwrap().is_empty(),
            "nothing made when not needed"
        );

        let mut session = Session::with(true, fake(false), always);
        assert!(session.wants(&error));
        assert_eq!(
            session.path_for(Path::new("/data/a/b.txt")).unwrap(),
            Path::new("/frozen/a/b.txt")
        );
        assert_eq!(
            session.path_for(Path::new("/data/c.txt")).unwrap(),
            Path::new("/frozen/c.txt")
        );
        assert!(session.path_for(Path::new("/elsewhere/x")).is_err());
        drop(session);
        assert_eq!(*log.lock().unwrap(), ["create", "delete one"]);

        // A failure to make one is remembered, not retried for every file.
        log.lock().unwrap().clear();
        let mut session = Session::with(true, fake(true), always);
        assert_eq!(
            session.path_for(Path::new("/data/a")).unwrap_err(),
            "no rights"
        );
        assert_eq!(
            session.path_for(Path::new("/data/b")).unwrap_err(),
            "no rights"
        );
        drop(session);
        assert_eq!(*log.lock().unwrap(), ["create"]);
    }
}
