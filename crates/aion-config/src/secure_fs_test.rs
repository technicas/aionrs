use super::*;

#[cfg(unix)]
#[test]
fn harden_file_removes_group_and_other_bits() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("auth.json");
    std::fs::write(&file, "{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

    harden_private_file(&file);

    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "credential files must not be group/other readable");
}

#[cfg(unix)]
#[test]
fn harden_dir_restricts_the_directory() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("aionrs");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();

    harden_private_dir(&sub);

    let mode = std::fs::metadata(&sub).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "config directories must not be group/other accessible");
}

#[cfg(not(unix))]
#[test]
fn hardening_is_a_noop_that_does_not_panic_on_windows() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("auth.json");
    std::fs::write(&file, "{}").unwrap();
    harden_private_file(&file);
    harden_private_dir(dir.path());
    // Windows files under the user profile inherit a profile-scoped ACL;
    // there is no std API to assert on it here.
    assert!(file.exists());
}
