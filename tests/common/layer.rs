//! Builds layer archives, including ones no honest tool would create.

use tar::{Builder, EntryType, Header};

pub struct Layer(Builder<Vec<u8>>);

impl Default for Layer {
    fn default() -> Self {
        Self::new()
    }
}

impl Layer {
    pub fn new() -> Self {
        Self(Builder::new(Vec::new()))
    }

    /// Adds an entry without any check. Names are limited to 100 bytes.
    pub fn raw(mut self, header: &Header, content: &[u8]) -> Self {
        self.0.append(header, content).unwrap();
        self
    }

    pub fn file(self, path: &str, content: &str) -> Self {
        self.raw(
            &header(EntryType::Regular, path, "", content.len() as u64, 0o644),
            content.as_bytes(),
        )
    }

    pub fn file_with_mode(self, path: &str, content: &str, mode: u32) -> Self {
        self.raw(
            &header(EntryType::Regular, path, "", content.len() as u64, mode),
            content.as_bytes(),
        )
    }

    pub fn dir(self, path: &str) -> Self {
        self.raw(&header(EntryType::Directory, path, "", 0, 0o755), b"")
    }

    pub fn symlink(self, path: &str, target: &str) -> Self {
        self.raw(&header(EntryType::Symlink, path, target, 0, 0o777), b"")
    }

    pub fn hard_link(self, path: &str, target: &str) -> Self {
        self.raw(&header(EntryType::Link, path, target, 0, 0o644), b"")
    }

    pub fn device(self, kind: EntryType, path: &str, major: u32, minor: u32) -> Self {
        let mut header = header(kind, path, "", 0, 0o666);
        header.set_device_major(major).unwrap();
        header.set_device_minor(minor).unwrap();
        header.set_cksum();
        self.raw(&header, b"")
    }

    /// Adds PAX records that apply to the next entry.
    pub fn pax(mut self, records: &[(&str, &[u8])]) -> Self {
        self.0
            .append_pax_extensions(records.iter().copied())
            .unwrap();
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.0.into_inner().unwrap()
    }
}

pub fn header(kind: EntryType, path: &str, link: &str, size: u64, mode: u32) -> Header {
    let mut header = Header::new_ustar();
    let old = header.as_old_mut();
    old.name[..path.len()].copy_from_slice(path.as_bytes());
    old.linkname[..link.len()].copy_from_slice(link.as_bytes());
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(1_600_000_000);
    header.set_cksum();
    header
}
