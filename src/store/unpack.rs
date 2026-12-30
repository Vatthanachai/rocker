//! Unpacks one image layer into the form overlayfs reads directly.
//!
//! A layer comes from the network and is unpacked as root, so every path in it
//! is treated as hostile. The `tar` crate only parses the archive. All writes go
//! through a file descriptor of the target directory:
//!
//! - parent directories are opened with `RESOLVE_IN_ROOT`, so a symlink in the
//!   layer can never lead outside of it;
//! - the last path component is only used with calls that do not follow
//!   symlinks.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, Dir, FileType, Gid, Mode, OFlags, RawMode, ResolveFlags, Stat, Timespec, Timestamps,
    Uid, XattrFlags, chmodat, chownat, fchmod, fchown, fsetxattr, futimens, linkat, major, makedev,
    minor, mkdirat, mknodat, openat, openat2, statat, symlinkat, unlinkat, utimensat,
};
use rustix::io::Errno;
use tar::EntryType;
use thiserror::Error;

/// Prefix of names that mark a deletion.
const WHITEOUT: &[u8] = b".wh.";
/// Marks its directory as hiding everything below it in lower layers.
const OPAQUE: &[u8] = b".wh..wh..opq";
/// Other names reserved by AUFS. They carry no content.
const AUFS_RESERVED: &[u8] = b".wh..wh.";

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Whether the process may do what unpacking an image exactly requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privilege {
    /// Keep owners and file capabilities, and mark opaque directories with the
    /// `trusted.` attribute that a normal overlay mount reads.
    Root,
    /// Leave owners and file capabilities out and use the `user.` attribute.
    /// Such a store only works with an overlay mounted with `userxattr`; it
    /// exists so that tests can run without root.
    Unprivileged,
}

impl Privilege {
    fn opaque_attribute(self) -> &'static str {
        match self {
            Self::Root => "trusted.overlay.opaque",
            Self::Unprivileged => "user.overlay.opaque",
        }
    }
}

/// Why a layer could not be unpacked.
#[derive(Debug, Error)]
pub enum UnpackError {
    #[error("corrupt layer archive: {0}")]
    Archive(io::Error),
    #[error("refusing layer entry {path:?}: {reason}")]
    Refused { path: PathBuf, reason: String },
    #[error("cannot unpack layer entry {path:?}: {source}")]
    Entry { path: PathBuf, source: io::Error },
}

/// Unpacks the uncompressed tar `archive` into the empty directory `target` and
/// returns the total size of its regular files.
///
/// # Errors
///
/// Fails on the first entry that is corrupt, unsafe, or cannot be written. The
/// content of `target` must then be thrown away.
pub fn unpack(
    archive: impl Read,
    target: BorrowedFd<'_>,
    privilege: Privilege,
) -> Result<u64, UnpackError> {
    let mut unpacker = Unpacker {
        root: target,
        privilege,
        directory_times: Vec::new(),
        size: 0,
    };
    let mut archive = tar::Archive::new(archive);
    for entry in archive.entries().map_err(UnpackError::Archive)? {
        let mut entry = entry.map_err(UnpackError::Archive)?;
        if entry.header().entry_type() == EntryType::XGlobalHeader {
            continue;
        }
        let path = entry.path_bytes().into_owned();
        unpacker
            .entry(&path, &mut entry)
            .map_err(|failure| failure.at(&path))?;
    }
    unpacker.finish()?;
    Ok(unpacker.size)
}

/// Failure of one entry, before its path is added.
enum Failure {
    Refused(String),
    Archive(io::Error),
    Io(io::Error),
}

impl Failure {
    fn refused(reason: impl Into<String>) -> Self {
        Self::Refused(reason.into())
    }

    fn at(self, path: &[u8]) -> UnpackError {
        let path = PathBuf::from(OsStr::from_bytes(path));
        match self {
            Self::Refused(reason) => UnpackError::Refused { path, reason },
            Self::Archive(source) => UnpackError::Archive(source),
            Self::Io(source) => UnpackError::Entry { path, source },
        }
    }
}

impl From<Errno> for Failure {
    fn from(errno: Errno) -> Self {
        Self::Io(errno.into())
    }
}

/// A path inside the layer: no `..`, no whiteout names, no leading slash.
/// Empty for the layer root.
type LayerPath<'a> = Vec<&'a OsStr>;

/// Splits a path from the archive.
fn split_path(path: &[u8]) -> Result<LayerPath<'_>, Failure> {
    if path.is_empty() {
        return Err(Failure::refused("the path is empty"));
    }
    if path.contains(&0) {
        return Err(Failure::refused("the path contains a NUL byte"));
    }
    let mut parts = Vec::new();
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => return Err(Failure::refused("the path contains \"..\"")),
            _ => parts.push(OsStr::from_bytes(part)),
        }
    }
    Ok(parts)
}

/// Whiteout names are only meaningful as the last component of an entry.
fn refuse_whiteout_names(parts: &[&OsStr]) -> Result<(), Failure> {
    if parts
        .iter()
        .any(|part| part.as_bytes().starts_with(WHITEOUT))
    {
        return Err(Failure::refused("a whiteout name is used as a path"));
    }
    Ok(())
}

/// Owner, mode, times and attributes of an entry.
struct Metadata {
    uid: u32,
    gid: u32,
    mode: RawMode,
    modified: Timespec,
    attributes: Vec<(String, Vec<u8>)>,
}

impl Metadata {
    fn read<R: Read>(entry: &mut tar::Entry<'_, R>) -> Result<Self, Failure> {
        let header = entry.header();
        let id = |value: io::Result<u64>, what: &str| {
            value
                .map_err(Failure::Archive)?
                .try_into()
                .map_err(|_| Failure::refused(format!("the {what} is out of range")))
        };
        // The tar crate has already applied the PAX values for both IDs.
        let uid = id(header.uid(), "user ID")?;
        let gid = id(header.gid(), "group ID")?;
        let mode = header.mode().map_err(Failure::Archive)? & 0o7777;
        let mut modified = Timespec {
            tv_sec: header
                .mtime()
                .map_err(Failure::Archive)?
                .try_into()
                .unwrap_or(0),
            tv_nsec: 0,
        };
        let mut attributes = Vec::new();
        if let Some(extensions) = entry.pax_extensions().map_err(Failure::Archive)? {
            for extension in extensions {
                let extension = extension.map_err(Failure::Archive)?;
                let Ok(key) = extension.key() else {
                    return Err(Failure::refused("a PAX key is not valid UTF-8"));
                };
                if key == "mtime" {
                    modified = extension
                        .value()
                        .ok()
                        .and_then(parse_time)
                        .ok_or_else(|| Failure::refused("the PAX mtime is invalid"))?;
                } else if let Some(name) = key.strip_prefix("SCHILY.xattr.")
                    && is_allowed_attribute(name)
                {
                    attributes.push((name.to_owned(), extension.value_bytes().to_vec()));
                }
            }
        }
        Ok(Self {
            uid,
            gid,
            mode,
            modified,
            attributes,
        })
    }

    fn times(&self) -> Timestamps {
        Timestamps {
            last_access: self.modified,
            last_modification: self.modified,
        }
    }
}

/// Attributes under `trusted.` and `user.overlay.` would let a layer change how
/// overlayfs interprets it.
fn is_allowed_attribute(name: &str) -> bool {
    name == "security.capability"
        || (name.starts_with("user.") && !name.starts_with("user.overlay."))
}

/// Parses a PAX time such as `1700000000.25`.
fn parse_time(text: &str) -> Option<Timespec> {
    let (seconds, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut tv_sec: i64 = seconds.parse().ok()?;
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut tv_nsec = 0;
    for index in 0..9 {
        let digit = fraction.as_bytes().get(index).map_or(0, |b| b - b'0');
        tv_nsec = tv_nsec * 10 + i64::from(digit);
    }
    // The fraction of a negative time points further into the past.
    if text.starts_with('-') && tv_nsec > 0 {
        tv_sec = tv_sec.checked_sub(1)?;
        tv_nsec = 1_000_000_000 - tv_nsec;
    }
    Some(Timespec { tv_sec, tv_nsec })
}

struct Unpacker<'a> {
    root: BorrowedFd<'a>,
    privilege: Privilege,
    /// Applied at the end, because adding files changes a directory's time.
    directory_times: Vec<(PathBuf, Timestamps)>,
    size: u64,
}

impl Unpacker<'_> {
    fn entry<R: Read>(
        &mut self,
        raw_path: &[u8],
        entry: &mut tar::Entry<'_, R>,
    ) -> Result<(), Failure> {
        let path = split_path(raw_path)?;
        let mut kind = entry.header().entry_type();
        if is_regular(kind) && raw_path.ends_with(b"/") {
            // Archives older than POSIX mark directories only by the slash.
            kind = EntryType::Directory;
        }
        let Some((&name, parents)) = path.split_last() else {
            if kind != EntryType::Directory {
                return Err(Failure::refused("the layer root is not a directory"));
            }
            let metadata = Metadata::read(entry)?;
            let root = openat(self.root, ".", DIR_FLAGS, Mode::empty())?;
            self.apply(root.as_fd(), &metadata)?;
            self.directory_times
                .push((PathBuf::from("."), metadata.times()));
            return Ok(());
        };
        refuse_whiteout_names(parents)?;

        if name.as_bytes().starts_with(WHITEOUT) {
            if !is_regular(kind) {
                return Err(Failure::refused("a whiteout is not a regular file"));
            }
            return self.whiteout(parents, name.as_bytes());
        }

        // Read first, so that a corrupt entry does not replace anything.
        let metadata = Metadata::read(entry)?;
        let link = match kind {
            EntryType::Link | EntryType::Symlink => {
                let link = entry
                    .link_name_bytes()
                    .ok_or_else(|| Failure::refused("the link has no target"))?;
                if link.is_empty() || link.contains(&0) {
                    return Err(Failure::refused("the link target is invalid"));
                }
                link.into_owned()
            }
            _ => Vec::new(),
        };

        let parent = self.create_parents(parents)?;
        let parent = parent.as_fd();
        match kind {
            EntryType::Directory => {
                let directory = self.directory(parent, name)?;
                self.apply(directory.as_fd(), &metadata)?;
                self.directory_times
                    .push((path.iter().collect(), metadata.times()));
            }
            EntryType::Symlink => {
                self.remove(parent, name)?;
                symlinkat(OsStr::from_bytes(&link), parent, name)?;
                self.apply_to_special(parent, name, &metadata)?;
            }
            EntryType::Link => self.hard_link(&link, parent, name)?,
            EntryType::Char | EntryType::Block => {
                let part = |value: io::Result<Option<u32>>| {
                    Ok::<_, Failure>(value.map_err(Failure::Archive)?.unwrap_or(0))
                };
                let device = makedev(
                    part(entry.header().device_major())?,
                    part(entry.header().device_minor())?,
                );
                if kind == EntryType::Char && device == 0 {
                    // On overlayfs this would silently delete a file.
                    return Err(Failure::refused("character device 0/0 is reserved"));
                }
                let file_type = match kind {
                    EntryType::Char => FileType::CharacterDevice,
                    _ => FileType::BlockDevice,
                };
                self.remove(parent, name)?;
                mknodat(parent, name, file_type, Mode::RUSR, device)?;
                self.apply_to_special(parent, name, &metadata)?;
            }
            EntryType::Fifo => {
                self.remove(parent, name)?;
                mknodat(parent, name, FileType::Fifo, Mode::RUSR, 0)?;
                self.apply_to_special(parent, name, &metadata)?;
            }
            _ if is_regular(kind) => {
                self.remove(parent, name)?;
                self.regular_file(parent, name, entry, &metadata)?;
            }
            other => {
                return Err(Failure::refused(format!(
                    "unsupported entry type {:?}",
                    char::from(other.as_byte())
                )));
            }
        }
        Ok(())
    }

    fn regular_file<R: Read>(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        entry: &mut tar::Entry<'_, R>,
        metadata: &Metadata,
    ) -> Result<(), Failure> {
        let file = openat(
            parent,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let mut file = File::from(file);
        let expected = entry.size();
        let copied = copy(entry, &mut file)?;
        if copied != expected {
            return Err(Failure::Archive(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("a file ends after {copied} of {expected} bytes"),
            )));
        }
        self.size = self.size.saturating_add(copied);
        self.apply(file.as_fd(), metadata)?;
        futimens(&file, &metadata.times())?;
        Ok(())
    }

    /// Creates a directory, or keeps the one the layer already created.
    fn directory(&self, parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Failure> {
        let mut hides_lower = false;
        if let Some(existing) = stat_entry(parent, name)?
            && file_type(&existing) != FileType::Directory
        {
            hides_lower = is_whiteout(&existing);
            self.remove(parent, name)?;
        }
        match mkdirat(parent, name, Mode::from_raw_mode(0o755)) {
            Ok(()) => {
                let directory = openat(parent, name, DIR_FLAGS, Mode::empty())?;
                // The umask may have removed bits.
                fchmod(&directory, Mode::from_raw_mode(0o755))?;
                if hides_lower {
                    // Deleted and created again: do not merge with the old one.
                    self.set_opaque(directory.as_fd())?;
                }
                Ok(directory)
            }
            Err(Errno::EXIST) => Ok(openat(parent, name, DIR_FLAGS, Mode::empty())?),
            Err(errno) => Err(errno.into()),
        }
    }

    fn hard_link(
        &self,
        target: &[u8],
        parent: BorrowedFd<'_>,
        name: &OsStr,
    ) -> Result<(), Failure> {
        let target = split_path(target)?;
        refuse_whiteout_names(&target)?;
        let Some((&target_name, target_parents)) = target.split_last() else {
            return Err(Failure::refused("the hard link points at the layer root"));
        };
        let missing = || Failure::refused("the hard link target is not in this layer");
        let target_parent = match self.open_directory(target_parents) {
            Ok(directory) => directory,
            Err(Errno::NOENT | Errno::NOTDIR) => return Err(missing()),
            Err(errno) => return Err(errno.into()),
        };
        let found = stat_entry(target_parent.as_fd(), target_name)?.ok_or_else(missing)?;
        if is_whiteout(&found) {
            return Err(missing());
        }
        if file_type(&found) == FileType::Directory {
            return Err(Failure::refused("the hard link points at a directory"));
        }
        if let Some(existing) = stat_entry(parent, name)? {
            if (existing.st_dev, existing.st_ino) == (found.st_dev, found.st_ino) {
                return Ok(());
            }
            if file_type(&existing) == FileType::Directory {
                // The target could be inside the directory being replaced.
                return Err(Failure::refused("a hard link replaces a directory"));
            }
            self.remove(parent, name)?;
        }
        // Without SYMLINK_FOLLOW a symlink is linked itself.
        linkat(&target_parent, target_name, parent, name, AtFlags::empty())?;
        Ok(())
    }

    /// Handles `.wh.` names. A whiteout only hides lower layers, wherever it
    /// appears in the archive, so content of this layer always wins.
    fn whiteout(&self, parents: &[&OsStr], name: &[u8]) -> Result<(), Failure> {
        if name == OPAQUE {
            let parent = self.create_parents(parents)?;
            return self.set_opaque(parent.as_fd());
        }
        if name.starts_with(AUFS_RESERVED) {
            return Ok(());
        }
        let hidden = &name[WHITEOUT.len()..];
        if matches!(hidden, b"" | b"." | b"..") {
            return Err(Failure::refused("the whiteout names no file"));
        }
        let hidden = OsStr::from_bytes(hidden);
        let parent = self.create_parents(parents)?;
        match stat_entry(parent.as_fd(), hidden)? {
            Some(existing) if file_type(&existing) == FileType::Directory => {
                let directory = openat(&parent, hidden, DIR_FLAGS, Mode::empty())?;
                self.set_opaque(directory.as_fd())
            }
            Some(_) => Ok(()),
            None => Ok(mknodat(
                &parent,
                hidden,
                FileType::CharacterDevice,
                Mode::empty(),
                0,
            )?),
        }
    }

    fn set_opaque(&self, directory: BorrowedFd<'_>) -> Result<(), Failure> {
        Ok(fsetxattr(
            directory,
            self.privilege.opaque_attribute(),
            b"y",
            XattrFlags::empty(),
        )?)
    }

    /// Opens a directory of the layer. Symlinks on the way are followed as if
    /// the layer were the whole file system.
    fn open_directory(&self, parts: &[&OsStr]) -> Result<OwnedFd, Errno> {
        let path: PathBuf = if parts.is_empty() {
            PathBuf::from(".")
        } else {
            parts.iter().collect()
        };
        self.open_in_root(&path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC)
    }

    fn open_in_root(&self, path: &Path, flags: OFlags) -> Result<OwnedFd, Errno> {
        loop {
            match openat2(
                self.root,
                path,
                flags,
                Mode::empty(),
                ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS | ResolveFlags::NO_XDEV,
            ) {
                // The kernel asks for another try when something on the system
                // was renamed during the lookup.
                Err(Errno::AGAIN | Errno::INTR) => {}
                result => return result,
            }
        }
    }

    /// Opens the parent directory of an entry, creating what is missing.
    fn create_parents(&self, parts: &[&OsStr]) -> Result<OwnedFd, Failure> {
        match self.open_directory(parts) {
            Ok(directory) => return Ok(directory),
            Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(errno) => return Err(errno.into()),
        }
        let mut current = self.open_directory(&[])?;
        for depth in 1..=parts.len() {
            let name = parts[depth - 1];
            current = match self.open_directory(&parts[..depth]) {
                Ok(directory) => directory,
                Err(errno @ (Errno::NOENT | Errno::NOTDIR)) => {
                    match stat_entry(current.as_fd(), name)? {
                        // A whiteout followed by new content below it.
                        Some(existing) if is_whiteout(&existing) => {}
                        None => {}
                        Some(existing) if file_type(&existing) == FileType::Symlink => {
                            return Err(Failure::refused(
                                "a parent directory is a symlink to nowhere",
                            ));
                        }
                        Some(_) => return Err(errno.into()),
                    }
                    self.directory(current.as_fd(), name)?
                }
                Err(errno) => return Err(errno.into()),
            };
        }
        Ok(current)
    }

    /// Removes whatever the layer already put at `name`.
    fn remove(&self, parent: BorrowedFd<'_>, name: &OsStr) -> Result<(), Failure> {
        remove_tree(parent, name).map_err(Failure::from)
    }

    /// Sets owner, mode and attributes of an open file or directory. The order
    /// matters: changing the owner clears set-user-ID and file capabilities.
    fn apply(&self, file: BorrowedFd<'_>, metadata: &Metadata) -> Result<(), Failure> {
        if self.privilege == Privilege::Root {
            fchown(file, Some(owner(metadata.uid)?), Some(group(metadata.gid)?))?;
        }
        fchmod(file, Mode::from_raw_mode(metadata.mode))?;
        for (name, value) in &metadata.attributes {
            if self.privilege == Privilege::Root || !name.starts_with("security.") {
                fsetxattr(file, name.as_str(), value, XattrFlags::empty())?;
            }
        }
        Ok(())
    }

    /// Like [`Self::apply`] for entries that must not be opened. Their
    /// attributes are ignored.
    fn apply_to_special(
        &self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        metadata: &Metadata,
    ) -> Result<(), Failure> {
        if self.privilege == Privilege::Root {
            chownat(
                parent,
                name,
                Some(owner(metadata.uid)?),
                Some(group(metadata.gid)?),
                AtFlags::SYMLINK_NOFOLLOW,
            )?;
        }
        let created = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if file_type(&created) != FileType::Symlink {
            // Follows symlinks, but this is the node created just now.
            chmodat(
                parent,
                name,
                Mode::from_raw_mode(metadata.mode),
                AtFlags::empty(),
            )?;
        }
        utimensat(parent, name, &metadata.times(), AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(())
    }

    fn finish(&self) -> Result<(), UnpackError> {
        for (path, times) in &self.directory_times {
            match self.open_in_root(path, DIR_FLAGS) {
                Ok(directory) => futimens(&directory, times),
                // Replaced by a later entry.
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(()),
                Err(errno) => Err(errno),
            }
            .map_err(|errno| UnpackError::Entry {
                path: path.clone(),
                source: errno.into(),
            })?;
        }
        Ok(())
    }
}

fn is_regular(kind: EntryType) -> bool {
    matches!(
        kind,
        EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse
    )
}

/// `-1` means "unchanged" to the kernel and is not a valid ID.
fn owner(uid: u32) -> Result<Uid, Failure> {
    if uid == u32::MAX {
        return Err(Failure::refused("the user ID is out of range"));
    }
    Ok(Uid::from_raw(uid))
}

fn group(gid: u32) -> Result<Gid, Failure> {
    if gid == u32::MAX {
        return Err(Failure::refused("the group ID is out of range"));
    }
    Ok(Gid::from_raw(gid))
}

fn file_type(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode)
}

fn is_whiteout(stat: &Stat) -> bool {
    file_type(stat) == FileType::CharacterDevice
        && major(stat.st_rdev) == 0
        && minor(stat.st_rdev) == 0
}

/// Metadata of an entry itself, or `None` if it does not exist.
fn stat_entry(parent: BorrowedFd<'_>, name: &OsStr) -> Result<Option<Stat>, Errno> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(errno) => Err(errno),
    }
}

/// Copies file content, telling archive errors from errors of the target.
fn copy(from: &mut impl Read, to: &mut File) -> Result<u64, Failure> {
    let mut buffer = vec![0; 64 * 1024];
    let mut copied = 0;
    loop {
        let count = match from.read(&mut buffer) {
            Ok(0) => return Ok(copied),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Failure::Archive(error)),
        };
        to.write_all(&buffer[..count]).map_err(Failure::Io)?;
        copied += count as u64;
    }
}

/// Removes a file or directory tree without following symlinks. Missing files
/// are fine.
fn remove_tree(parent: BorrowedFd<'_>, name: &OsStr) -> Result<(), Errno> {
    match stat_entry(parent, name)? {
        None => return Ok(()),
        Some(stat) if file_type(&stat) != FileType::Directory => {
            return unlinkat(parent, name, AtFlags::empty());
        }
        Some(_) => {}
    }
    let directory = openat(parent, name, DIR_FLAGS, Mode::empty())?;
    // Collected first: removing while listing may skip entries.
    let mut children = Vec::new();
    for child in Dir::read_from(&directory)? {
        let child = child?;
        let child_name = child.file_name().to_bytes();
        if !matches!(child_name, b"." | b"..") {
            children.push(OsStr::from_bytes(child_name).to_owned());
        }
    }
    for child in children {
        remove_tree(directory.as_fd(), &child)?;
    }
    unlinkat(parent, name, AtFlags::REMOVEDIR)
}
