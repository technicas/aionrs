//! Best-effort tightening of credential-bearing files.
//!
//! On Unix this is a real guarantee (`0600` file, `0700` directory). On
//! Windows there is no portable ACL API in std; files under the user profile
//! already inherit a profile-scoped ACL (the user, SYSTEM and Administrators),
//! so the functions are deliberately no-ops there. Callers must not fail the
//! operation when hardening fails — a log line is enough.

use std::path::Path;

/// Restrict a file to its owner (Unix `0600`).
pub(crate) fn harden_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(e) => tracing::warn!(
                target: "aion_config",
                path = %path.display(),
                error = %e,
                "failed to restrict credential file permissions"
            ),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Restrict a directory to its owner (Unix `0700`).
pub(crate) fn harden_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)) {
            Ok(()) => {}
            Err(e) => tracing::warn!(
                target: "aion_config",
                path = %path.display(),
                error = %e,
                "failed to restrict config directory permissions"
            ),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
#[path = "secure_fs_test.rs"]
mod secure_fs_test;
