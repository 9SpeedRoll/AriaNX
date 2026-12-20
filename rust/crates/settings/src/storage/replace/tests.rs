use super::*;
use crate::{ProfileStore, Settings};

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("artemis-swap-{}", id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// Model libnx's non-overwriting rename on a desktop filesystem.
fn fat(from: &Path, to: &Path) -> io::Result<()> {
    if to.try_exists()? {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

// Horizon can reject a rename while the file is open. Windows normally
// shares delete access, so require exclusive access at the rename boundary.
#[cfg(windows)]
#[test]
fn switch_rename_requires_closed_staging_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let tree = Tree::new();
    for name in ["server.der", "settings.json"] {
        let path = tree.0.join(name);
        for bytes in [b"first".as_slice(), b"replacement"] {
            install(&path, bytes, |from, to| {
                drop(OpenOptions::new().read(true).share_mode(0).open(from)?);
                fat(from, to)
            })
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
    assert_eq!(fs::read_dir(&tree.0).unwrap().count(), 2);
}

#[test]
fn repeated_fat_save_and_failed_install_restore_old_file() {
    let tree = Tree::new();
    let path = tree.0.join("settings.json");
    let swap = Swap::new(&path).unwrap();
    install(&path, b"first", fat).unwrap();
    install(&path, b"second", fat).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second");
    for fail_at in [&swap.next, &swap.previous, &path] {
        let err = install(&path, b"third", |from, to| {
            if to == fail_at && (to != path || from == swap.next) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            fat(from, to)
        })
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), b"second");
    }
    install(&path, b"retry", fat).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"retry");
    assert_eq!(fs::read_dir(&tree.0).unwrap().count(), 1);
}

#[test]
fn failed_restore_and_interrupted_retry_preserve_the_only_committed_copy() {
    let tree = Tree::new();
    let path = tree.0.join("profile.json");
    let swap = Swap::new(&path).unwrap();
    let prior = br#"{"profiles":[{"id":"kept"}]}"#;
    fs::write(&path, prior).unwrap();
    for _ in 0..2 {
        // Both install and restore fail after the old target moves aside.
        assert!(install(&path, b"uncommitted", |from, to| {
            if to == path && from.parent() == Some(&swap.dir) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            fat(from, to)
        })
        .is_err());
        assert!(!path.exists());
        assert_eq!(fs::read(&swap.previous).unwrap(), prior);
        // No default library is created and an import source stays read-only.
        assert_eq!(
            ProfileStore::load(&tree.0).unwrap().active().unwrap().id,
            "kept"
        );
        assert!(!path.exists());
    }
    install(&path, br#"{"profiles":[]}"#, fat).unwrap();
    assert!(ProfileStore::load(&tree.0).unwrap().list().is_empty());
    assert!(!swap.dir.exists());
}

#[test]
fn power_loss_at_each_rename_boundary_is_recoverable() {
    for boundary in 0..=5 {
        let tree = Tree::new();
        let path = tree.0.join("artemis_motion.json");
        let swap = Swap::new(&path).unwrap();
        fs::write(&path, br#"{"allow_gamepad_motion_sensors":false}"#).unwrap();
        swap.begin().unwrap();
        if boundary >= 1 {
            fs::write(&swap.next, br#"{"allow_gamepad_motion_sensors":true}"#).unwrap();
        }
        if boundary >= 2 {
            fat(&path, &swap.previous).unwrap();
        }
        if boundary >= 3 {
            fat(&swap.next, &path).unwrap();
        }
        if boundary >= 4 {
            fs::remove_file(&swap.previous).unwrap();
        }
        if boundary >= 5 {
            fs::remove_file(&swap.marker).unwrap();
        }
        let settings = Settings::load(&tree.0).unwrap();
        assert_eq!(settings.stream.forward_motion, boundary >= 3);
        install(&path, b"{}", fat).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        assert!(!swap.dir.exists());
    }
}

#[test]
fn conflicts_and_unrecognized_backups_are_never_overwritten_or_deleted() {
    let tree = Tree::new();
    let path = tree.0.join("server.der");
    let swap = Swap::new(&path).unwrap();
    fs::write(&path, b"old").unwrap();
    fs::create_dir(&swap.dir).unwrap();
    fs::write(&swap.previous, b"foreign").unwrap();
    assert!(install(&path, b"new", fat).is_err());
    assert_eq!(fs::read(&swap.previous).unwrap(), b"foreign");
    assert_eq!(fs::read(&path).unwrap(), b"old");
    fs::remove_file(&swap.previous).unwrap();
    let outcome = install(&path, b"new", |from, to| {
        if from == swap.next {
            fs::write(to, b"concurrent")?;
        }
        fat(from, to)
    });
    assert!(outcome.is_err());
    assert!(readable(&path).is_err());
    assert!(install(&path, b"retry", fat).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"concurrent");
    assert_eq!(fs::read(&swap.previous).unwrap(), b"old");
    assert_eq!(fs::read(&swap.next).unwrap(), b"new");
}

#[test]
fn destination_created_during_first_install_does_not_trigger_replacement() {
    let tree = Tree::new();
    let path = tree.0.join("server.der");
    let result = install(&path, b"first", |from, to| {
        fs::write(to, b"other")?;
        fat(from, to)
    });
    assert_eq!(result.unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&path).unwrap(), b"other");
    assert_eq!(fs::read_dir(&tree.0).unwrap().count(), 1);
}

#[test]
fn unrelated_rename_errors_never_move_the_destination() {
    let tree = Tree::new();
    let path = tree.0.join("settings.json");
    fs::write(&path, b"old").unwrap();
    let error = install(
        &path,
        b"new",
        |_, _| Err(ErrorKind::PermissionDenied.into()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(fs::read_dir(&tree.0).unwrap().count(), 1);
}
