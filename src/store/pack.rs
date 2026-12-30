//! Turns what a build step has written into a layer. The opposite of
//! [`super::unpack()`].

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use rustix::io::Errno;
use tar::{Builder, EntryType, Header};

use super::StoreError;
use super::files::Context;
use super::unpack::{WHITEOUT, is_allowed_attribute, opaque_attribute};
use crate::Privilege;

/// Longest path and link target that fit into an ordinary header.
const NAME_LENGTH: usize = 100;

/// Removes what a layer cannot contain: sockets, and attributes that are only
/// valid for this overlay mount or that [`super::unpack()`] would ignore.
///
/// # Errors
///
/// Fails if a file cannot be changed.
pub(super) fn clean(directory: &Path, privilege: Privilege) -> Result<(), StoreError> {
    clean_attributes(directory, privilege)?;
    for path in children(directory)? {
        let kind = fs::symlink_metadata(&path)
            .context("read", &path)?
            .file_type();
        if kind.is_socket() {
            fs::remove_file(&path).context("remove", &path)?;
        } else if kind.is_dir() {
            clean(&path, privilege)?;
        } else if kind.is_file() {
            clean_attributes(&path, privilege)?;
        }
    }
    Ok(())
}

fn clean_attributes(path: &Path, privilege: Privilege) -> Result<(), StoreError> {
    let opaque = opaque_attribute(privilege);
    for name in attribute_names(path)? {
        if name == opaque || is_allowed_attribute(&name) {
            continue;
        }
        match rustix::fs::lremovexattr(path, name.as_str()) {
            // Attributes of security modules belong to the host.
            Err(Errno::PERM | Errno::ACCESS | Errno::OPNOTSUPP)
                if name.starts_with("security.") => {}
            result => result.context("change", path)?,
        }
    }
    Ok(())
}

fn attribute_names(path: &Path) -> Result<Vec<String>, StoreError> {
    let length = match rustix::fs::llistxattr_query(path) {
        Err(Errno::OPNOTSUPP) => 0,
        length => length.context("read", path)?,
    };
    if length == 0 {
        return Ok(Vec::new());
    }
    // Nothing changes the files anymore, so the length stays the same.
    let mut names = vec![0_u8; length];
    let length = rustix::fs::llistxattr(path, &mut names[..]).context("read", path)?;
    names.truncate(length);
    let mut names: Vec<String> = names
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn attribute(path: &Path, name: &str) -> Result<Vec<u8>, StoreError> {
    let length = rustix::fs::lgetxattr_query(path, name).context("read", path)?;
    let mut value = vec![0; length];
    let length = rustix::fs::lgetxattr(path, name, &mut value[..]).context("read", path)?;
    value.truncate(length);
    Ok(value)
}

/// Sorted, so that the same files always make the same layer.
fn children(directory: &Path) -> Result<Vec<PathBuf>, StoreError> {
    let mut paths = fs::read_dir(directory)
        .context("read", directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()
        .context("read", directory)?;
    paths.sort();
    Ok(paths)
}

/// Writes the content of the writable layer `directory` as a tar archive and
/// returns the total size of its regular files. The archive only depends on the
/// files, their owners, modes, whole seconds of their times, and attributes. The
/// time of the root directory is left out.
///
/// # Errors
///
/// Fails if a file cannot be read, has a name reserved for deletions, or if
/// `output` fails.
pub fn pack(directory: &Path, output: impl Write, privilege: Privilege) -> Result<u64, StoreError> {
    let mut packer = Packer {
        root: directory,
        archive: Builder::new(output),
        links: HashMap::new(),
        privilege,
        size: 0,
    };
    let meta = fs::symlink_metadata(directory).context("read", directory)?;
    packer.directory(directory, &meta)?;
    packer.archive.finish().context("pack", directory)?;
    Ok(packer.size)
}

/// An empty field is not a valid number, so all of them start as zero.
fn new_header(kind: EntryType) -> Header {
    let mut header = Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header
}

struct Packer<'a, W: Write> {
    root: &'a Path,
    archive: Builder<W>,
    /// Name in the archive of files that have several names.
    links: HashMap<(u64, u64), Vec<u8>>,
    privilege: Privilege,
    size: u64,
}

impl<W: Write> Packer<'_, W> {
    /// Path in the archive.
    fn name(&self, path: &Path) -> Vec<u8> {
        let relative = path.strip_prefix(self.root).unwrap_or(path);
        relative.as_os_str().as_bytes().to_vec()
    }

    fn directory(&mut self, path: &Path, meta: &Metadata) -> Result<(), StoreError> {
        let mut name = self.name(path);
        if name.is_empty() {
            name.push(b'.');
        }
        name.push(b'/');
        self.append(
            path,
            &name,
            meta,
            EntryType::Directory,
            b"",
            &mut io::empty(),
        )?;

        let opaque = opaque_attribute(self.privilege);
        if attribute_names(path)?.iter().any(|name| name == opaque)
            && attribute(path, opaque)? == b"y"
        {
            self.whiteout(path, OsStr::new(".wh..opq"))?;
        }
        for child in children(path)? {
            self.entry(&child)?;
        }
        Ok(())
    }

    fn entry(&mut self, path: &Path) -> Result<(), StoreError> {
        let meta = fs::symlink_metadata(path).context("read", path)?;
        let kind = meta.file_type();
        let file_name = path.file_name().unwrap_or_default();
        if file_name.as_bytes().starts_with(WHITEOUT) {
            return Err(StoreError::ReservedName {
                path: self.name(path),
            });
        }
        if kind.is_char_device() && meta.rdev() == 0 {
            return self.whiteout(path.parent().unwrap_or(self.root), file_name);
        }
        if kind.is_dir() {
            return self.directory(path, &meta);
        }

        let name = self.name(path);
        if meta.nlink() > 1 {
            let inode = (meta.dev(), meta.ino());
            if let Some(first) = self.links.get(&inode) {
                let first = first.clone();
                return self.append(
                    path,
                    &name,
                    &meta,
                    EntryType::Link,
                    &first,
                    &mut io::empty(),
                );
            }
            self.links.insert(inode, name.clone());
        }
        let nothing = &mut io::empty();
        if kind.is_file() {
            let mut file = File::open(path).context("read", path)?;
            self.size = self.size.saturating_add(meta.len());
            self.append(path, &name, &meta, EntryType::Regular, b"", &mut file)
        } else if kind.is_symlink() {
            let target = fs::read_link(path).context("read", path)?;
            let target = target.as_os_str().as_bytes();
            self.append(path, &name, &meta, EntryType::Symlink, target, nothing)
        } else if kind.is_char_device() {
            self.append(path, &name, &meta, EntryType::Char, b"", nothing)
        } else if kind.is_block_device() {
            self.append(path, &name, &meta, EntryType::Block, b"", nothing)
        } else if kind.is_fifo() {
            self.append(path, &name, &meta, EntryType::Fifo, b"", nothing)
        } else {
            // A socket. Removed by `clean`.
            Ok(())
        }
    }

    /// Marks something of a lower layer as deleted.
    fn whiteout(&mut self, parent: &Path, hidden: &OsStr) -> Result<(), StoreError> {
        let mut file_name = WHITEOUT.to_vec();
        file_name.extend(hidden.as_bytes());
        let path = parent.join(OsStr::from_bytes(&file_name));
        let mut header = new_header(EntryType::Regular);
        header.set_mode(0o600);
        self.write(
            &path,
            header,
            &self.name(&path),
            b"",
            Vec::new(),
            &mut io::empty(),
        )
    }

    fn append(
        &mut self,
        path: &Path,
        name: &[u8],
        meta: &Metadata,
        kind: EntryType,
        link: &[u8],
        content: &mut dyn io::Read,
    ) -> Result<(), StoreError> {
        let mut header = new_header(kind);
        let mut records: Vec<(String, Vec<u8>)> = Vec::new();
        header.set_mode(meta.mode() & 0o7777);
        header.set_uid(meta.uid().into());
        header.set_gid(meta.gid().into());
        // The root directory changes with everything that is put into it.
        let modified = if path == self.root { 0 } else { meta.mtime() };
        match modified.try_into() {
            Ok(seconds) => header.set_mtime(seconds),
            // Before 1970.
            Err(_) => records.push(("mtime".to_owned(), modified.to_string().into())),
        }
        match kind {
            EntryType::Regular => header.set_size(meta.len()),
            EntryType::Char | EntryType::Block => {
                let device = meta.rdev();
                header
                    .set_device_major(rustix::fs::major(device))
                    .and_then(|()| header.set_device_minor(rustix::fs::minor(device)))
                    .context("pack", path)?;
            }
            _ => {}
        }
        if matches!(kind, EntryType::Regular | EntryType::Directory) {
            for name in attribute_names(path)? {
                if is_allowed_attribute(&name) {
                    let value = attribute(path, &name)?;
                    records.push((format!("SCHILY.xattr.{name}"), value));
                }
            }
        }
        self.write(path, header, name, link, records, content)
    }

    fn write(
        &mut self,
        path: &Path,
        mut header: Header,
        name: &[u8],
        link: &[u8],
        mut records: Vec<(String, Vec<u8>)>,
        content: &mut dyn io::Read,
    ) -> Result<(), StoreError> {
        for (record, value) in [("path", name), ("linkpath", link)] {
            if value.len() > NAME_LENGTH {
                records.push((record.to_owned(), value.to_vec()));
            }
        }
        if !records.is_empty() {
            let records = records
                .iter()
                .map(|(key, value)| (key.as_str(), &value[..]));
            self.archive
                .append_pax_extensions(records)
                .context("pack", path)?;
        }
        let old = header.as_old_mut();
        for (field, value) in [(&mut old.name, name), (&mut old.linkname, link)] {
            let length = value.len().min(NAME_LENGTH);
            field[..length].copy_from_slice(&value[..length]);
        }
        header.set_cksum();
        self.archive.append(&header, content).context("pack", path)
    }
}
