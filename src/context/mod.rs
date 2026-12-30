//! The directory that a build may copy files from.
//!
//! This only decides what to copy. The files are opened later, by
//! [`crate::runtime`], which refuses symlinks on its own. So a file that is
//! replaced in between cannot lead outside.

mod ignore;
mod pattern;

use std::collections::VecDeque;
use std::fs::{self, FileType};
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::runtime::{CopyEntry, CopySource, EntryKind};
use ignore::IgnoreList;
use pattern::{Pattern, is_pattern};

/// As many symlinks as the kernel follows.
const MAX_SYMLINKS: usize = 40;

/// Files a build can use.
#[derive(Debug)]
pub struct BuildContext {
    root: PathBuf,
    ignored: IgnoreList,
}

/// Why files cannot be taken from the context.
#[derive(Debug, Error)]
pub enum ContextError {
    #[error("the build context {path:?} is not a directory")]
    NotADirectory { path: PathBuf },
    #[error("{path}: {reason}")]
    InvalidIgnoreFile { path: PathBuf, reason: String },
    #[error("{0}")]
    InvalidPattern(String),
    #[error("{0:?} is not in the build context, or .dockerignore excludes it")]
    NotFound(String),
    #[error("{path:?} is a {kind}, which cannot be copied")]
    Unsupported { path: String, kind: &'static str },
    #[error("the build context has a file name that is not valid UTF-8: {0:?}")]
    InvalidName(PathBuf),
    #[error("too many symlinks: {0:?}")]
    TooManySymlinks(String),
    #[error("cannot read {path:?}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

type Result<T> = std::result::Result<T, ContextError>;

/// Removes `.`, `..` and extra slashes as if the path started at the root.
fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

impl BuildContext {
    /// Opens a directory. `<dockerfile>.dockerignore` is used instead of
    /// `.dockerignore` if it exists.
    ///
    /// # Errors
    ///
    /// Fails if `root` is not a directory or the list of ignored files is
    /// invalid.
    pub fn open(root: &Path, dockerfile: &Path) -> Result<Self> {
        let not_found = |source| ContextError::Io {
            path: root.to_owned(),
            source,
        };
        let root = fs::canonicalize(root).map_err(not_found)?;
        if !root.is_dir() {
            return Err(ContextError::NotADirectory { path: root });
        }
        let mut specific = dockerfile.as_os_str().to_owned();
        specific.push(".dockerignore");
        let mut ignored = IgnoreList::default();
        for path in [PathBuf::from(specific), root.join(".dockerignore")] {
            match fs::read_to_string(&path) {
                Ok(content) => {
                    ignored = IgnoreList::parse(&content)
                        .map_err(|reason| ContextError::InvalidIgnoreFile { path, reason })?;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => return Err(ContextError::Io { path, source }),
            }
        }
        Ok(Self { root, ignored })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Everything that a source of `COPY` stands for. Only a pattern can have
    /// more than one result, or none.
    ///
    /// # Errors
    ///
    /// Fails if a path is not found or something cannot be copied.
    pub fn find(&self, source: &str) -> Result<Vec<CopySource>> {
        let path = normalize(source);
        let is_pattern = is_pattern(&path);
        let paths = if is_pattern {
            self.expand(&path)?
        } else {
            vec![path]
        };
        let mut found = Vec::new();
        for path in paths {
            found.extend(self.source(&path)?);
        }
        if found.is_empty() && !is_pattern {
            return Err(ContextError::NotFound(source.to_owned()));
        }
        Ok(found)
    }

    /// Paths that match a pattern, sorted.
    fn expand(&self, pattern: &str) -> Result<Vec<String>> {
        let mut paths = vec![String::new()];
        for part in pattern.split('/') {
            let matcher = Pattern::parse(part, false).map_err(ContextError::InvalidPattern)?;
            let mut next = Vec::new();
            for parent in &paths {
                let Some((directory, kind)) = self.resolve(parent)? else {
                    continue;
                };
                if !kind.is_dir() {
                    continue;
                }
                let names = self.names(&directory)?;
                next.extend(
                    names
                        .iter()
                        .filter(|name| matcher.matches(name))
                        .map(|name| join(parent, name)),
                );
            }
            paths = next;
        }
        Ok(paths)
    }

    /// Follows symlinks as if the context were the whole file system. Returns
    /// the path without symlinks, or `None` if it does not exist.
    fn resolve(&self, path: &str) -> Result<Option<(String, FileType)>> {
        let split = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
        let mut remaining = VecDeque::from(split(path));
        let mut current = String::new();
        let mut kind = self.kind(&current)?;
        let mut symlinks = 0;
        while let Some(part) = remaining.pop_front() {
            match part.as_str() {
                "" | "." => continue,
                ".." => {
                    current.truncate(current.rfind('/').unwrap_or(0));
                    kind = self.kind(&current)?;
                    continue;
                }
                _ => {}
            }
            let next = join(&current, &part);
            let Some(next_kind) = self.kind(&next)? else {
                return Ok(None);
            };
            if next_kind.is_symlink() {
                symlinks += 1;
                if symlinks > MAX_SYMLINKS {
                    return Err(ContextError::TooManySymlinks(path.to_owned()));
                }
                let target = self.link(&next)?;
                if target.starts_with('/') {
                    current.clear();
                    kind = self.kind(&current)?;
                }
                for part in split(&target).into_iter().rev() {
                    remaining.push_front(part);
                }
            } else {
                current = next;
                kind = Some(next_kind);
            }
        }
        Ok(kind.map(|kind| (current, kind)))
    }

    /// `None` if nothing at this path is part of the context.
    fn source(&self, path: &str) -> Result<Option<CopySource>> {
        let Some((actual, kind)) = self.resolve(path)? else {
            return Ok(None);
        };
        let ignored = self.ignored.ignores(path) || self.ignored.ignores(&actual);
        let mut entries = Vec::new();
        if kind.is_dir() {
            if ignored && !self.ignored.has_exceptions() {
                return Ok(None);
            }
            self.walk(&actual, "", &mut entries)?;
            if ignored && entries.is_empty() {
                return Ok(None);
            }
        } else if ignored {
            return Ok(None);
        } else {
            let kind = entry_kind(&actual, kind)?.ok_or_else(|| ContextError::Unsupported {
                path: actual.clone(),
                kind: "socket",
            })?;
            entries.push(CopyEntry {
                path: String::new(),
                kind,
            });
        }
        Ok(Some(CopySource {
            // Of the symlink, not of what it points at.
            name: path.rsplit('/').next().unwrap_or_default().to_owned(),
            path: actual,
            is_directory: kind.is_dir(),
            entries,
        }))
    }

    /// Lists what is below `top`, parents first.
    fn walk(&self, top: &str, below: &str, entries: &mut Vec<CopyEntry>) -> Result<()> {
        let directory = join(top, below);
        let directory = directory.trim_end_matches('/');
        for name in self.names(directory)? {
            let path = join(directory, &name);
            let relative = join(below, &name);
            let ignored = self.ignored.ignores(&path);
            if ignored && !self.ignored.has_exceptions() {
                continue;
            }
            // Removed since the directory was read.
            let Some(kind) = self.kind(&path)? else {
                continue;
            };
            if kind.is_dir() {
                let position = entries.len();
                self.walk(top, &relative, entries)?;
                // An ignored directory only exists for what it contains.
                if !ignored || entries.len() > position {
                    let entry = CopyEntry {
                        path: relative,
                        kind: EntryKind::Directory,
                    };
                    entries.insert(position, entry);
                }
            } else if !ignored && let Some(kind) = entry_kind(&path, kind)? {
                entries.push(CopyEntry {
                    path: relative,
                    kind,
                });
            }
        }
        Ok(())
    }

    fn names(&self, directory: &str) -> Result<Vec<String>> {
        let path = self.root.join(directory);
        let error = |source| ContextError::Io {
            path: path.clone(),
            source,
        };
        let mut names = Vec::new();
        for entry in fs::read_dir(&path).map_err(error)? {
            let entry = entry.map_err(error)?;
            let name = entry.file_name().into_string();
            names.push(name.map_err(|_| ContextError::InvalidName(entry.path()))?);
        }
        names.sort();
        Ok(names)
    }

    fn kind(&self, path: &str) -> Result<Option<FileType>> {
        let path = self.root.join(path);
        match fs::symlink_metadata(&path) {
            Ok(meta) => Ok(Some(meta.file_type())),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(source) => Err(ContextError::Io { path, source }),
        }
    }

    fn link(&self, path: &str) -> Result<String> {
        let path = self.root.join(path);
        match fs::read_link(&path) {
            Ok(target) => target
                .into_os_string()
                .into_string()
                .map_err(|_| ContextError::InvalidName(path)),
            Err(source) => Err(ContextError::Io { path, source }),
        }
    }
}

/// `None` for sockets, which have no content.
fn entry_kind(path: &str, kind: FileType) -> Result<Option<EntryKind>> {
    let unsupported = |kind| {
        Err(ContextError::Unsupported {
            path: path.to_owned(),
            kind,
        })
    };
    if kind.is_file() {
        Ok(Some(EntryKind::File))
    } else if kind.is_symlink() {
        Ok(Some(EntryKind::Symlink))
    } else if kind.is_socket() {
        Ok(None)
    } else if kind.is_fifo() {
        unsupported("named pipe")
    } else {
        unsupported("device")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A context next to a file that must stay out of reach.
    fn context(files: &[&str], ignore: &str) -> (tempfile::TempDir, BuildContext) {
        let base = tempfile::tempdir().unwrap();
        fs::write(base.path().join("outside"), "secret").unwrap();
        let root = base.path().join("context");
        fs::create_dir(&root).unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        fs::write(root.join(".dockerignore"), ignore).unwrap();
        let context = BuildContext::open(&root, &root.join("Dockerfile")).unwrap();
        (base, context)
    }

    fn listed(context: &BuildContext, source: &str) -> Vec<String> {
        let sources = context.find(source).unwrap();
        sources
            .iter()
            .flat_map(|source| {
                source
                    .entries
                    .iter()
                    .map(|entry| join(&source.path, &entry.path))
                    .map(|path| path.trim_end_matches('/').to_owned())
            })
            .collect()
    }

    #[test]
    fn lists_files_directories_and_patterns() {
        let files = ["a.txt", "b.txt", "c.md", "d/x", "d/e/y"];
        let (_base, context) = context(&files, "");
        assert_eq!(listed(&context, "a.txt"), ["a.txt"]);
        assert_eq!(listed(&context, "./d/"), ["d/e", "d/e/y", "d/x"]);
        assert_eq!(listed(&context, "*.txt"), ["a.txt", "b.txt"]);
        assert_eq!(listed(&context, "d/[x-z]"), ["d/x"]);
        assert_eq!(listed(&context, "*/e"), ["d/e/y"]);
        assert_eq!(listed(&context, ".").len(), 8);
        for pattern in ["*.zip", "nope/*", "a.txt/*"] {
            assert_eq!(context.find(pattern).unwrap(), [], "{pattern}");
        }
        for missing in ["nope", "a.txt/x"] {
            assert!(
                matches!(context.find(missing), Err(ContextError::NotFound(name)) if name == missing),
                "{missing}"
            );
        }
    }

    /// AC-008-5 and AC-008-6
    #[test]
    fn ignored_files_do_not_exist() {
        let files = ["Dockerfile", "a", "d/x", "d/keep", "e/x"];
        let (_base, context) = context(&files, "Dockerfile\nd\n!d/keep\ne\n.dockerignore\n");
        assert_eq!(listed(&context, "."), ["a", "d", "d/keep"]);
        assert_eq!(listed(&context, "d"), ["d/keep"]);
        assert_eq!(listed(&context, "*"), ["a", "d/keep"]);
        for source in ["Dockerfile", "d/x", "e", "e/x"] {
            assert!(context.find(source).is_err(), "{source}");
        }
    }

    /// AC-008-4
    #[test]
    fn nothing_outside_can_be_found() {
        let (base, context) = context(&["a", "d/x", "secret"], "secret");
        let root = context.root().to_owned();
        let outside = base.path().join("outside");
        for (name, target) in [
            ("relative", Path::new("../outside")),
            ("deep", Path::new("../../../../../../../../etc/passwd")),
            ("absolute", outside.as_path()),
            ("parent", Path::new("..")),
            ("to-secret", Path::new("secret")),
            ("loop", Path::new("loop")),
        ] {
            symlink(target, root.join(name)).unwrap();
        }
        for source in [
            "../outside",
            "/../outside",
            "d/../../outside",
            "relative",
            "deep",
            "absolute",
            "parent/outside",
            "to-secret",
            "loop",
        ] {
            assert!(context.find(source).is_err(), "{source}");
        }
        // The parent of the context is the context itself.
        assert_eq!(listed(&context, "parent/a"), ["a"]);
        assert_eq!(listed(&context, "../a"), ["a"]);
        // Below a directory, symlinks are copied as they are.
        let all = &context.find(".").unwrap()[0];
        let link = all.entries.iter().find(|entry| entry.path == "relative");
        assert_eq!(link.unwrap().kind, EntryKind::Symlink);
    }

    #[test]
    fn a_symlink_keeps_its_name() {
        let (_base, context) = context(&["d/x"], "");
        symlink("/d", context.root().join("link")).unwrap();
        symlink("d/x", context.root().join("file")).unwrap();
        let source = &context.find("link").unwrap()[0];
        assert_eq!((source.path.as_str(), source.is_directory), ("d", true));
        let source = &context.find("file").unwrap()[0];
        assert_eq!(
            (source.name.as_str(), source.path.as_str()),
            ("file", "d/x")
        );
    }

    #[test]
    fn special_files_are_refused_and_sockets_skipped() {
        let (_base, context) = context(&["d/x"], "");
        let socket = context.root().join("d/socket");
        let _listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        assert_eq!(listed(&context, "d"), ["d/x"]);
        assert!(context.find("d/socket").is_err());
        let fifo = context.root().join("d/fifo");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR,
            0,
        )
        .unwrap();
        let error = context.find("d").unwrap_err();
        assert!(error.to_string().contains("named pipe"), "{error}");
    }

    #[test]
    fn a_dockerfile_can_have_its_own_ignore_file() {
        let (_base, context) = context(&["a", "b"], "a");
        let dockerfile = context.root().join("other");
        fs::write(context.root().join("other.dockerignore"), "b").unwrap();
        let context = BuildContext::open(context.root(), &dockerfile).unwrap();
        assert!(context.find("a").is_ok());
        assert!(context.find("b").is_err());
    }

    #[test]
    fn the_context_has_to_be_a_directory() {
        let (base, _context) = context(&["a"], "");
        let open = |name: &str| BuildContext::open(&base.path().join(name), Path::new("x"));
        assert!(matches!(
            open("outside"),
            Err(ContextError::NotADirectory { .. })
        ));
        assert!(matches!(open("nope"), Err(ContextError::Io { .. })));
    }
}
