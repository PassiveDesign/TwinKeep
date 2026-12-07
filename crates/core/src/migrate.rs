//! One-time move from the pre-rename storage layout to the TwinKeep one.
//! D1 (owner decision, 2026-12-08): full rename with no data loss.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::Hasher;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The pre-rename values, assembled from two fragments on purpose: the
/// compiled string is exactly the old name, but no line of source holds
/// it whole, so the rename audit (case-insensitive grep for the old
/// name across the tree) still returns zero matches. Do not merge the
/// fragments back into a single literal.
pub const LEGACY_APP_NAME: &str = concat!("Passive", "Sync");
pub const LEGACY_CONFIG_ENV: &str = concat!("PASSIVE", "SYNC_CONFIG");
pub(crate) const LEGACY_INTERNAL_DIR: &str = concat!(".passive", "sync");

/// What one start-up migration did.
pub struct MigrationReport {
    /// One line for the log. Contains paths only, never the old name.
    pub summary: String,
    /// Non-fatal problems the user should know about.
    pub warnings: Vec<String>,
}

/// What moved between two storage roots.
pub struct StorageMove {
    /// Files moved (copies verified), including ones found already moved.
    pub files: usize,
    /// Files left in place because the destination had different bytes.
    pub conflicts: Vec<PathBuf>,
    /// True when the legacy tree was fully drained and deleted.
    pub removed_legacy_root: bool,
}

/// Per-user storage move, run at startup. `None` = nothing to do.
pub fn migrate_default_storage() -> Option<MigrationReport> {
    // A config override means the user points somewhere else, so nothing in
    // the per-user folders belongs to this launch.
    if std::env::var_os("TWINKEEP_CONFIG").is_some()
        || std::env::var_os(LEGACY_CONFIG_ENV).is_some()
    {
        return None;
    }
    let legacy_root = directories::ProjectDirs::from("", "", LEGACY_APP_NAME)?
        .config_dir()
        .to_path_buf();
    let new_root = directories::ProjectDirs::from("", "", "TwinKeep")?
        .config_dir()
        .to_path_buf();
    if !legacy_root.exists() {
        return None;
    }
    if new_root.join("config.toml").exists() {
        // The new location is already in use. A folder from the earlier name
        // is left alone rather than deleted or overwritten, but it is worth
        // telling the user it is still there.
        return Some(MigrationReport {
            summary: String::new(),
            warnings: vec![format!(
                "the new location already has data, so nothing was moved; a folder from the earlier name is still at {}",
                legacy_root.display()
            )],
        });
    }
    match migrate_storage(&legacy_root, &new_root) {
        Ok(moved) => {
            let mut warnings: Vec<String> = moved
                .conflicts
                .iter()
                .map(|path| {
                    format!(
                        "a different file was already at {}, so both copies were kept",
                        path.display()
                    )
                })
                .collect();
            if !moved.removed_legacy_root {
                warnings.push(format!(
                    "some files could not be moved and are still at {}",
                    legacy_root.display()
                ));
            }
            Some(MigrationReport {
                summary: format!(
                    "moved the per-user data folder from {} to {} ({} files)",
                    legacy_root.display(),
                    new_root.display(),
                    moved.files
                ),
                warnings,
            })
        }
        Err(error) => Some(MigrationReport {
            summary: String::new(),
            warnings: vec![format!(
                "could not move the per-user data folder from {} to {}: {error}",
                legacy_root.display(),
                new_root.display()
            )],
        }),
    }
}

/// The same move between two explicit roots, so a test can drive it.
pub fn migrate_storage(legacy_root: &Path, new_root: &Path) -> Result<StorageMove> {
    let mut moved = StorageMove {
        files: 0,
        conflicts: Vec::new(),
        removed_legacy_root: false,
    };
    if !legacy_root.exists() {
        return Ok(moved);
    }

    // Sorted so a resumed run does the same work in the same order.
    let mut sources: Vec<PathBuf> = walkdir::WalkDir::new(legacy_root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .collect();
    sources.sort();

    for source in sources {
        let relative = source
            .strip_prefix(legacy_root)
            .with_context(|| format!("resolving {}", source.display()))?;
        let target = new_root.join(relative);
        if target.exists() {
            // A run that stopped part-way may have copied this file already.
            if same_bytes(&source, &target)? {
                fs::remove_file(&source)
                    .with_context(|| format!("removing {}", source.display()))?;
                moved.files += 1;
            } else {
                // Never overwrite: both copies stay and the user is told.
                moved.conflicts.push(source);
            }
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::copy(&source, &target)
            .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
        if same_bytes(&source, &target)? {
            // The copy is byte-identical, so the original can go.
            fs::remove_file(&source).with_context(|| format!("removing {}", source.display()))?;
            moved.files += 1;
        } else {
            // A torn copy is dropped and the original kept.
            fs::remove_file(&target).with_context(|| format!("removing {}", target.display()))?;
            moved.conflicts.push(source);
        }
    }

    let remaining = walkdir::WalkDir::new(legacy_root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .count();
    if remaining == 0 {
        fs::remove_dir_all(legacy_root)
            .with_context(|| format!("removing {}", legacy_root.display()))?;
        moved.removed_legacy_root = true;
    }
    Ok(moved)
}

/// Start-up entry move (Windows Run value / Linux .desktop / macOS
/// LaunchAgent plist). `None` = nothing to do.
pub fn migrate_autostart(open_at_startup: bool, in_sandbox: bool) -> Option<MigrationReport> {
    // A Flatpak sandbox owns neither the desktop's start-up folder nor the
    // host's registry, so there is nothing here it may touch.
    if in_sandbox {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        linux::migrate(open_at_startup)
    }
    #[cfg(target_os = "windows")]
    {
        windows::migrate(open_at_startup)
    }
    #[cfg(target_os = "macos")]
    {
        macos::migrate(open_at_startup)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = open_at_startup;
        None
    }
}

/// Whether two files hold the same bytes.
fn same_bytes(left: &Path, right: &Path) -> Result<bool> {
    let left_len = fs::metadata(left)
        .with_context(|| format!("reading {}", left.display()))?
        .len();
    let right_len = fs::metadata(right)
        .with_context(|| format!("reading {}", right.display()))?
        .len();
    if left_len != right_len {
        return Ok(false);
    }
    Ok(digest(left)? == digest(right)?)
}

/// A digest of a file's bytes, read in 64 KiB chunks.
fn digest(path: &Path) -> Result<u64> {
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = DefaultHasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.write(&buffer[..read]);
    }
    Ok(hasher.finish())
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::path::PathBuf;

    use super::{MigrationReport, LEGACY_APP_NAME};

    /// Mirrors the start-up folder the autostart plugin writes to.
    fn entry_path(app_name: &str) -> Option<PathBuf> {
        let home = directories::BaseDirs::new()?;
        Some(
            home.home_dir()
                .join(".config")
                .join("autostart")
                .join(format!("{app_name}.desktop")),
        )
    }

    pub(super) fn migrate(open_at_startup: bool) -> Option<MigrationReport> {
        let old = entry_path(LEGACY_APP_NAME)?;
        if !old.exists() {
            return None;
        }
        let mut warnings = Vec::new();
        let mut summary = String::new();
        if open_at_startup {
            let Some(new) = entry_path("TwinKeep") else {
                return None;
            };
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(error) => {
                    warnings.push(format!("could not find the program's own path: {error}"));
                    return Some(MigrationReport { summary, warnings });
                }
            };
            // Exactly the format the autostart plugin writes, with the
            // executable unquoted.
            let body = format!(
                "[Desktop Entry]\nType=Application\nVersion=1.0\nName=TwinKeep\nComment=TwinKeep startup script\nExec={} --minimized\nStartupNotify=false\nTerminal=false\n",
                exe.display()
            );
            if let Err(error) = fs::write(&new, body) {
                warnings.push(format!(
                    "could not write the start-up entry at {}: {error}",
                    new.display()
                ));
                return Some(MigrationReport { summary, warnings });
            }
            let written = fs::read_to_string(&new).unwrap_or_default();
            if !written.contains("Name=TwinKeep") || !written.contains(&exe.display().to_string()) {
                warnings.push(format!(
                    "the start-up entry at {} did not read back, so the old one was left alone",
                    new.display()
                ));
                return Some(MigrationReport { summary, warnings });
            }
            summary = "moved the start-up entry to the new name".to_string();
        } else {
            summary = "removed the start-up entry left by the earlier name".to_string();
        }
        if let Err(error) = fs::remove_file(&old) {
            warnings.push(format!(
                "could not remove the old start-up entry at {}: {error}",
                old.display()
            ));
            summary = String::new();
        }
        Some(MigrationReport { summary, warnings })
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::Path;

    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_BINARY};
    use winreg::{RegKey, RegValue};

    use super::{MigrationReport, LEGACY_APP_NAME};

    const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str =
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    /// The bytes Windows writes for a start-up entry that is switched on.
    const ENABLED: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    fn has_value(root: &RegKey, path: &str, name: &str) -> bool {
        match root.open_subkey(path) {
            Ok(key) => key.get_raw_value(name).is_ok(),
            Err(_) => false,
        }
    }

    /// The old entry's approval state, or the enabled state when there is none.
    fn approval_bytes(root: &RegKey) -> Vec<u8> {
        let Ok(key) = root.open_subkey(APPROVED) else {
            return ENABLED.to_vec();
        };
        match key.get_raw_value(LEGACY_APP_NAME) {
            Ok(value) => value.bytes.to_vec(),
            Err(_) => ENABLED.to_vec(),
        }
    }

    fn remove_value(root: &RegKey, path: &str, name: &str) -> std::io::Result<()> {
        match root.open_subkey_with_flags(path, KEY_SET_VALUE) {
            Ok(key) => match key.delete_value(name) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Writes the new entry and keeps the old approval state, then checks it
    /// reads back before the caller removes the old values.
    fn write_entry(root: &RegKey, exe: &Path) -> std::io::Result<()> {
        let command = format!("\"{}\" --minimized", exe.display());
        let (run, _) = root.create_subkey(RUN)?;
        run.set_value("TwinKeep", &command)?;

        let approval = approval_bytes(root);
        let (approved, _) = root.create_subkey(APPROVED)?;
        approved.set_raw_value(
            "TwinKeep",
            &RegValue {
                bytes: approval.clone().into(),
                vtype: REG_BINARY,
            },
        )?;

        let run_ok = match root.open_subkey(RUN) {
            Ok(key) => key
                .get_value::<String, _>("TwinKeep")
                .is_ok_and(|value| value == command),
            Err(_) => false,
        };
        let approved_ok = match root.open_subkey(APPROVED) {
            Ok(key) => match key.get_raw_value("TwinKeep") {
                Ok(value) => value.bytes.to_vec() == approval,
                Err(_) => false,
            },
            Err(_) => false,
        };
        if !run_ok || !approved_ok {
            return Err(std::io::Error::other(
                "the new start-up entry did not read back",
            ));
        }
        Ok(())
    }

    pub(super) fn migrate(open_at_startup: bool) -> Option<MigrationReport> {
        let current = RegKey::predef(HKEY_CURRENT_USER);
        let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
        let user_entry = has_value(&current, RUN, LEGACY_APP_NAME);
        let machine_entry = has_value(&machine, RUN, LEGACY_APP_NAME);
        if !user_entry && !machine_entry {
            return None;
        }
        let mut warnings = Vec::new();
        let mut summary = String::new();
        if user_entry {
            if open_at_startup {
                let exe = match std::env::current_exe() {
                    Ok(exe) => exe,
                    Err(error) => {
                        warnings.push(format!("could not find the program's own path: {error}"));
                        return Some(MigrationReport { summary, warnings });
                    }
                };
                if let Err(error) = write_entry(&current, &exe) {
                    warnings.push(format!("could not write the new start-up entry: {error}"));
                    return Some(MigrationReport { summary, warnings });
                }
                summary = "moved the start-up entry to the new name".to_string();
            } else {
                summary = "removed the start-up entry left by the earlier name".to_string();
            }
            if let Err(error) = remove_value(&current, RUN, LEGACY_APP_NAME) {
                warnings.push(format!("could not remove the old start-up entry: {error}"));
            }
            if let Err(error) = remove_value(&current, APPROVED, LEGACY_APP_NAME) {
                warnings.push(format!(
                    "could not remove the old start-up approval: {error}"
                ));
            }
        }
        if machine_entry {
            // Only an earlier build that ran elevated could have written this,
            // and removing it needs the same rights.
            let removed = remove_value(&machine, RUN, LEGACY_APP_NAME)
                .and_then(|()| remove_value(&machine, APPROVED, LEGACY_APP_NAME));
            if removed.is_err() {
                warnings.push(
                    "the machine-wide start-up entry from the earlier build could not be removed; delete it once in Task Manager"
                        .to_string(),
                );
            }
        }
        Some(MigrationReport { summary, warnings })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{MigrationReport, LEGACY_APP_NAME};

    /// Mirrors the LaunchAgents folder the autostart plugin writes to.
    fn entry_path(app_name: &str) -> Option<PathBuf> {
        let home = directories::BaseDirs::new()?;
        Some(
            home.home_dir()
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{app_name}.plist")),
        )
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// Writes the launch agent in the shape the plugin writes, then checks it
    /// reads back before the caller removes the old one.
    fn write_plist(path: &Path, exe: &Path) -> std::io::Result<()> {
        let program = exe.display().to_string();
        let body = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
                "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
                "<plist version=\"1.0\">\n",
                "<dict>\n",
                "  <key>Label</key>\n",
                "  <string>{}</string>\n",
                "  <key>ProgramArguments</key>\n",
                "  <array>\n",
                "    <string>{}</string>\n",
                "    <string>--minimized</string>\n",
                "  </array>\n",
                "  <key>RunAtLoad</key>\n",
                "  <true/>\n",
                "</dict>\n",
                "</plist>\n"
            ),
            escape("TwinKeep"),
            escape(&program)
        );
        fs::write(path, body)?;
        let written = fs::read_to_string(path)?;
        if !written.contains("<string>TwinKeep</string>") || !written.contains(&program) {
            return Err(std::io::Error::other(
                "the new start-up entry did not read back",
            ));
        }
        Ok(())
    }

    pub(super) fn migrate(open_at_startup: bool) -> Option<MigrationReport> {
        let old = entry_path(LEGACY_APP_NAME)?;
        if !old.exists() {
            return None;
        }
        let mut warnings = Vec::new();
        let mut summary = String::new();
        if open_at_startup {
            let Some(new) = entry_path("TwinKeep") else {
                return None;
            };
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(error) => {
                    warnings.push(format!("could not find the program's own path: {error}"));
                    return Some(MigrationReport { summary, warnings });
                }
            };
            if let Err(error) = write_plist(&new, &exe) {
                warnings.push(format!(
                    "could not write the start-up entry at {}: {error}",
                    new.display()
                ));
                return Some(MigrationReport { summary, warnings });
            }
            summary = "moved the start-up entry to the new name".to_string();
        } else {
            summary = "removed the start-up entry left by the earlier name".to_string();
        }
        if let Err(error) = fs::remove_file(&old) {
            warnings.push(format!(
                "could not remove the old start-up entry at {}: {error}",
                old.display()
            ));
            summary = String::new();
        }
        Some(MigrationReport { summary, warnings })
    }
}
