use std::{
    fs::{File, Metadata},
    io,
};

#[cfg(unix)]
pub(super) fn preserve_metadata(
    source: &File,
    metadata: &Metadata,
    replacement: &File,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    use nix::unistd::{Gid, Uid, fchown};

    if metadata.nlink() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Cannot save a hard-linked playlist atomically. Use symbolic links to share a playlist.",
        ));
    }

    let created = replacement.metadata()?;
    let uid = (created.uid() != metadata.uid()).then(|| Uid::from_raw(metadata.uid()));
    let gid = (created.gid() != metadata.gid()).then(|| Gid::from_raw(metadata.gid()));

    if uid.is_some() || gid.is_some() {
        fchown(replacement, uid, gid).map_err(io::Error::from)?;
    }

    replacement.set_permissions(metadata.permissions())?;
    copy_acl(source, replacement)
}

#[cfg(target_os = "linux")]
fn copy_acl(source: &File, replacement: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    use nix::libc::{ENODATA, ENOTSUP, fgetxattr, fremovexattr, fsetxattr};

    let name = c"system.posix_acl_access";
    // SAFETY: Both descriptors stay open. A null buffer and zero length query the size.
    let size = unsafe { fgetxattr(source.as_raw_fd(), name.as_ptr(), std::ptr::null_mut(), 0) };
    if size < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ENOTSUP) {
            return Ok(());
        }
        if error.raw_os_error() != Some(ENODATA) {
            return Err(error);
        }
        // SAFETY: The destination descriptor is open and the attribute name is NUL-terminated.
        if unsafe { fremovexattr(replacement.as_raw_fd(), name.as_ptr()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();

        return match error.raw_os_error() {
            Some(ENODATA | ENOTSUP) => Ok(()),
            _ => Err(error),
        };
    }

    let mut bytes = vec![0_u8; size as usize];
    // SAFETY: The buffer is writable for the supplied length.
    let read = unsafe {
        fgetxattr(
            source.as_raw_fd(),
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: The buffer contains the ACL just read from the source.
    if unsafe {
        fsetxattr(
            replacement.as_raw_fd(),
            name.as_ptr(),
            bytes.as_ptr().cast(),
            read as usize,
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn copy_acl(source: &File, replacement: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    use nix::libc::{ENOENT, ENOTSUP, c_int, c_void};

    const ACL_TYPE_EXTENDED: c_int = 0x100;

    // Darwin's sys/acl.h defines acl_t as an opaque pointer.
    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> *mut c_void;
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_set_fd_np(fd: c_int, acl: *mut c_void, acl_type: c_int) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    // SAFETY: The source descriptor remains open for the call.
    let mut acl = unsafe { acl_get_fd_np(source.as_raw_fd(), ACL_TYPE_EXTENDED) };

    if acl.is_null() {
        let error = io::Error::last_os_error();

        match error.raw_os_error() {
            Some(ENOTSUP) => return Ok(()),
            // An empty ACL also removes any permissions inherited by the temporary file.
            Some(ENOENT) => {
                // SAFETY: Zero requests a valid ACL with no entries.
                acl = unsafe { acl_init(0) };
            }
            _ => return Err(error),
        }
    }

    if acl.is_null() {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: Both descriptors are still open, and this function owns the allocated ACL.
    let result = if unsafe { acl_set_fd_np(replacement.as_raw_fd(), acl, ACL_TYPE_EXTENDED) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    };
    // SAFETY: acl_set_fd_np does not take ownership of the ACL.
    unsafe { acl_free(acl) };

    result
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn copy_acl(_source: &File, _replacement: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn preserve_metadata(
    _source: &File,
    metadata: &Metadata,
    replacement: &File,
) -> io::Result<()> {
    replacement.set_permissions(metadata.permissions())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
        process::Command,
    };

    use crate::player::utils::{JsonPlaylist, json_writer};

    fn acl_listing(path: &Path) -> Vec<String> {
        let listing = Command::new("/bin/ls")
            .args(["-len"])
            .arg(path)
            .output()
            .unwrap();

        assert!(listing.status.success());

        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .skip(1)
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test]
    async fn atomic_playlist_save_preserves_permissions_and_macos_acl() {
        let directory =
            std::env::temp_dir().join(format!("ffplayout-acl-{}", uuid::Uuid::new_v4()));
        let path = directory.join("playlist.json");
        let entry = "everyone deny execute";

        fs::create_dir(&directory).unwrap();
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        let chmod = Command::new("/bin/chmod")
            .args(["+a", entry])
            .arg(&path)
            .output()
            .unwrap();

        assert!(
            chmod.status.success(),
            "{}",
            String::from_utf8_lossy(&chmod.stderr)
        );

        let before = fs::metadata(&path).unwrap();
        let original_acl = acl_listing(&path);

        assert!(!original_acl.is_empty());

        json_writer(&path, JsonPlaylist::default()).await.unwrap();

        let after = fs::metadata(&path).unwrap();

        assert_eq!(acl_listing(&path), original_acl);
        assert_eq!(
            (after.mode(), after.uid(), after.gid()),
            (before.mode(), before.uid(), before.gid())
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
