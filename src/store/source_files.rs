//! Source reads stay relative to a held root and reject replaced path components.
use std::{fs::Metadata, io, path::Path};

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::{fs::File, os::unix::fs::MetadataExt, path::Component};

    pub struct SourceRoot {
        directory: File,
    }

    fn directories() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    impl SourceRoot {
        pub fn open(path: &Path) -> io::Result<Self> {
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "source root must be absolute",
                ));
            }
            let mut directory = File::from(open("/", directories(), Mode::empty())?);
            for component in path.components() {
                match component {
                    Component::RootDir => {}
                    Component::Normal(name) => {
                        directory =
                            File::from(openat(&directory, name, directories(), Mode::empty())?);
                    }
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "source root must be canonical",
                        ));
                    }
                }
            }
            Ok(Self { directory })
        }

        pub fn verify_path(&self, path: &Path) -> io::Result<()> {
            let current = Self::open(path)?;
            let held = self.directory.metadata()?;
            let reopened = current.directory.metadata()?;
            if held.dev() != reopened.dev() || held.ino() != reopened.ino() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "indexed root was replaced during discovery",
                ));
            }
            Ok(())
        }

        pub(super) fn open_regular_file(
            &self,
            relative: &Path,
            admitted: Option<&Metadata>,
            walked_inode: Option<u64>,
        ) -> io::Result<std::fs::File> {
            let mut directory = self.directory.try_clone()?;
            let mut components = relative.components().peekable();
            while let Some(component) = components.next() {
                let Component::Normal(name) = component else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "source path must stay below its root",
                    ));
                };
                if components.peek().is_some() {
                    directory = File::from(openat(&directory, name, directories(), Mode::empty())?);
                    continue;
                }
                // NONBLOCK prevents a replacement FIFO from blocking before its
                // type can be checked. It does not change regular-file reads.
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
                let file = File::from(openat(&directory, name, flags, Mode::empty())?);
                let opened = file.metadata()?;
                if !opened.is_file()
                    || admitted.is_some_and(|metadata| {
                        !metadata.is_file()
                            || opened.dev() != metadata.dev()
                            || opened.ino() != metadata.ino()
                    })
                    || walked_inode.is_some_and(|inode| inode != opened.ino())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "indexed source was replaced during discovery",
                    ));
                }
                return Ok(file);
            }
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source path must name a file",
            ))
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
    use cap_std::{
        ambient_authority,
        fs::{Dir, OpenOptions},
    };
    use std::path::Component;

    pub struct SourceRoot {
        directory: Dir,
    }

    fn same_file(a: &cap_std::fs::Metadata, b: &cap_std::fs::Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }

    impl SourceRoot {
        pub fn open(path: &Path) -> io::Result<Self> {
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "source root must be absolute",
                ));
            }
            let anchor = path.ancestors().last().unwrap();
            let mut directory = Dir::open_ambient_dir(anchor, ambient_authority())?;
            for component in path
                .strip_prefix(anchor)
                .map_err(io::Error::other)?
                .components()
            {
                let Component::Normal(name) = component else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "source root must be canonical",
                    ));
                };
                directory = directory.open_dir_nofollow(name)?;
            }
            Ok(Self { directory })
        }

        pub fn verify_path(&self, path: &Path) -> io::Result<()> {
            let current = Self::open(path)?;
            if !same_file(
                &self.directory.dir_metadata()?,
                &current.directory.dir_metadata()?,
            ) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "indexed root was replaced during discovery",
                ));
            }
            Ok(())
        }

        pub(super) fn open_regular_file(
            &self,
            relative: &Path,
            admitted: Option<&Metadata>,
            _walked_inode: Option<u64>,
        ) -> io::Result<std::fs::File> {
            let mut directory = self.directory.try_clone()?;
            let mut components = relative.components().peekable();
            while let Some(component) = components.next() {
                let Component::Normal(name) = component else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "source path must stay below its root",
                    ));
                };
                if components.peek().is_some() {
                    directory = directory.open_dir_nofollow(name)?;
                    continue;
                }
                let expected = directory.symlink_metadata(name)?;
                let mut options = OpenOptions::new();
                options.read(true).follow(FollowSymlinks::No);
                let file = directory.open_with(name, &options)?;
                let opened = file.metadata()?;
                if admitted.is_some_and(|metadata| !metadata.is_file())
                    || !expected.is_file()
                    || !opened.is_file()
                    || !same_file(&expected, &opened)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "indexed source was replaced during discovery",
                    ));
                }
                return Ok(file.into_std());
            }
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source path must name a file",
            ))
        }
    }
}

pub(crate) use platform::SourceRoot;

/// Per-file limit for optional worktree evidence and ripgrep source reads.
pub(crate) const FILE_BYTES: u64 = 8 << 20;

pub(crate) fn verified_text(root: &Path, path: &Path, hash: &str) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let held = SourceRoot::open(root).ok()?;
    let file = held.open_regular_file(relative, None, None).ok()?;
    if file.metadata().ok()?.len() > FILE_BYTES {
        return None;
    }
    let bytes = read_bytes(file, FILE_BYTES).ok()?;
    held.verify_path(root).ok()?;
    if blake3::hash(&bytes).to_hex().as_str() != hash {
        return None;
    }
    String::from_utf8(bytes).ok()
}

impl SourceRoot {
    pub fn open_file(
        &self,
        relative: &Path,
        admitted: &Metadata,
        walked_inode: Option<u64>,
    ) -> io::Result<std::fs::File> {
        self.open_regular_file(relative, Some(admitted), walked_inode)
    }

    pub fn read_limited(
        &self,
        relative: &Path,
        admitted: &Metadata,
        walked_inode: Option<u64>,
        limit: u64,
    ) -> io::Result<Vec<u8>> {
        read_bytes(self.open_file(relative, admitted, walked_inode)?, limit)
    }
}

fn read_bytes(file: impl io::Read, limit: u64) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "source exceeds read limit",
        ));
    }
    Ok(bytes)
}

impl SourceRoot {
    pub fn read(
        &self,
        relative: &Path,
        admitted: &Metadata,
        walked_inode: Option<u64>,
    ) -> io::Result<Vec<u8>> {
        self.read_limited(relative, admitted, walked_inode, u64::MAX)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    #[test]
    fn confined_reads_keep_root_and_reject_replacements() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/work.rs"), b"inside").unwrap();
        fs::write(outside.join("work.rs"), b"outside").unwrap();
        let admitted = fs::metadata(root.join("nested/work.rs")).unwrap();
        let held = SourceRoot::open(&root).unwrap();
        assert!(held.verify_path(&root).is_ok());
        let read = || held.read(Path::new("nested/work.rs"), &admitted, Some(admitted.ino()));
        assert_eq!(read().unwrap(), b"inside");

        fs::rename(root.join("nested/work.rs"), root.join("nested/saved.rs")).unwrap();
        symlink(outside.join("work.rs"), root.join("nested/work.rs")).unwrap();
        assert!(read().is_err());
        fs::remove_file(root.join("nested/work.rs")).unwrap();
        fs::write(root.join("nested/work.rs"), b"replacement").unwrap();
        assert!(read().is_err());

        fs::rename(root.join("nested"), root.join("saved")).unwrap();
        symlink(&outside, root.join("nested")).unwrap();
        assert!(read().is_err());
        assert!(
            held.read(Path::new("../outside/work.rs"), &admitted, None)
                .is_err()
        );

        fs::rename(&root, base.join("original-root")).unwrap();
        symlink(&outside, &root).unwrap();
        assert!(SourceRoot::open(&root).is_err());
        assert!(held.verify_path(&root).is_err());
        let saved = fs::metadata(base.join("original-root/saved/saved.rs")).unwrap();
        assert_eq!(
            held.read(Path::new("saved/saved.rs"), &saved, Some(saved.ino()))
                .unwrap(),
            b"inside"
        );
    }

    #[test]
    fn confined_root_rejects_symlink_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("actual/root")).unwrap();
        symlink(base.join("actual"), base.join("alias")).unwrap();
        assert!(SourceRoot::open(&base.join("alias/root")).is_err());
    }
}
