//! "Open TwinKeep at start-up": an entry the desktop reads when the user
//! signs in.
//!
//! Normally the autostart plugin writes that entry. Inside a Flatpak sandbox
//! it would land in the sandbox's own config folder, where the desktop never
//! looks, so there the XDG Background portal is asked to write it instead.
//! The portal also grants the app leave to keep running with no window open.

use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;

/// Makes the system's start-up entry match the preference. Turning it on
/// again rewrites the entry, which repairs it if the app has moved.
pub fn apply(handle: &AppHandle, enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if portal::sandboxed() {
        return portal::request(enabled);
    }
    let autostart = handle.autolaunch();
    let result = if enabled {
        autostart.enable()
    } else if autostart.is_enabled().unwrap_or(true) {
        autostart.disable()
    } else {
        Ok(())
    };
    result
        .map_err(|error| format!("Could not change whether TwinKeep opens at start-up: {error}"))
}

/// Puts the start-up entry in step with the preference when the app opens,
/// in case the config file was edited or the app was moved. The portal
/// cannot say whether an entry exists, so in a sandbox there is nothing to
/// repair unless the preference is on.
pub fn apply_at_launch(handle: &AppHandle, enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if portal::sandboxed() && !enabled {
        return Ok(());
    }
    apply(handle, enabled)
}

/// Whether the app is running inside a Flatpak sandbox, where the start-up
/// entry belongs to the desktop rather than to this program.
#[cfg(target_os = "linux")]
pub fn sandboxed() -> bool {
    portal::sandboxed()
}

/// Whether the app is running inside a sandbox. Only Linux has one here.
#[cfg(not(target_os = "linux"))]
pub fn sandboxed() -> bool {
    false
}

#[cfg(target_os = "linux")]
mod portal {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const DESTINATION: &str = "org.freedesktop.portal.Desktop";

    /// Whether the app is running inside a Flatpak sandbox.
    pub fn sandboxed() -> bool {
        Path::new("/.flatpak-info").exists()
    }

    /// Asks the portal to add or remove the start-up entry and waits for its
    /// answer, which can come after the desktop has asked the user.
    pub fn request(autostart: bool) -> Result<(), String> {
        let granted = request_background(autostart).map_err(|error| {
            format!("Could not change whether TwinKeep opens at start-up: {error}")
        })?;
        if autostart && !granted {
            return Err(
                "The desktop did not allow TwinKeep to open at start-up. \
                        It can be allowed again in the system settings for apps."
                    .into(),
            );
        }
        Ok(())
    }

    fn request_background(autostart: bool) -> Result<bool, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let fail = |error: zbus::Error| error.to_string();

        let connection = Connection::session().map_err(fail)?;
        // The portal answers on a request object whose path is made from
        // this connection's name and a token of our choosing.
        let sender = connection
            .unique_name()
            .ok_or("no name on the session bus")?
            .trim_start_matches(':')
            .replace('.', "_");
        let token = format!(
            "twinkeep_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        // Listen before asking, so a quick answer is not missed.
        let request = Proxy::new(
            &connection,
            DESTINATION,
            path,
            "org.freedesktop.portal.Request",
        )
        .map_err(fail)?;
        let mut answers = request.receive_signal("Response").map_err(fail)?;

        let background = Proxy::new(
            &connection,
            DESTINATION,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Background",
        )
        .map_err(fail)?;
        let commandline = vec![
            "twinkeep-desktop".to_string(),
            crate::MINIMIZED_FLAG.to_string(),
        ];
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("handle_token", Value::from(token.as_str()));
        options.insert(
            "reason",
            Value::from("Run sync jobs in the background and open when you sign in"),
        );
        options.insert("autostart", Value::from(autostart));
        options.insert("commandline", Value::from(commandline));
        let _: OwnedObjectPath = background
            .call("RequestBackground", &("", options))
            .map_err(fail)?;

        let answer = answers
            .next()
            .ok_or("the background portal did not answer")?;
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            answer.body().deserialize().map_err(fail)?;
        match code {
            0 => Ok(results
                .get("autostart")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(false)),
            1 => Err("the request was cancelled".into()),
            _ => Err("the background portal turned the request down".into()),
        }
    }
}
