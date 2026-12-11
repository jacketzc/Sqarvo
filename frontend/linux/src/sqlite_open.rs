//! Local file inspection for desktop open events and object-tree drops.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;

use gtk::gdk;
use gtk::gio;
use gtk::prelude::*;

const HEADER: &[u8; 16] = b"SQLite format 3\0";

#[derive(Clone)]
pub(crate) struct FileIdentity {
    // Keep the inode allocated until the dialog and its final worker request are finished.
    _pin: Arc<File>,
    identity: (u64, u64),
}

impl PartialEq for FileIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for FileIdentity {}

impl FileIdentity {
    pub fn property(&self) -> String {
        let (device, inode) = self.identity;
        format!("{device}:{inode}")
    }

    pub fn matches(&self, path: &Path) -> bool {
        path.metadata().is_ok_and(|metadata| {
            metadata.is_file() && (metadata.dev(), metadata.ino()) == self.identity
        })
    }
}

#[derive(Clone)]
pub(crate) struct SqliteFile {
    pub path: String,
    pub name: String,
    pub identity: FileIdentity,
}

impl std::fmt::Debug for SqliteFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SqliteFile").finish_non_exhaustive()
    }
}

impl SqliteFile {
    pub fn inspect(path: &Path) -> Result<Self, &'static str> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("dialogs.sqlite_open_path")?
            .to_owned();
        let path = path
            .canonicalize()
            .map_err(|_| "dialogs.sqlite_open_unreadable")?;
        let filename = path
            .to_str()
            .filter(|path| path.trim() == *path)
            .ok_or("dialogs.sqlite_open_path")?;
        let metadata = path
            .metadata()
            .map_err(|_| "dialogs.sqlite_open_unreadable")?;
        if !metadata.is_file() {
            return Err("dialogs.sqlite_open_unreadable");
        }
        // A path replaced by a FIFO between stat and open must not block the worker.
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| "dialogs.sqlite_open_unreadable")?;
        let metadata = file
            .metadata()
            .map_err(|_| "dialogs.sqlite_open_unreadable")?;
        if !metadata.is_file() {
            return Err("dialogs.sqlite_open_unreadable");
        }
        let mut header = [0; 100];
        if let Err(error) = file.read_exact(&mut header) {
            return Err(if error.kind() == ErrorKind::UnexpectedEof {
                "dialogs.sqlite_open_invalid"
            } else {
                "dialogs.sqlite_open_unreadable"
            });
        }
        if !header.starts_with(HEADER) {
            return Err("dialogs.sqlite_open_invalid");
        }
        Ok(Self {
            path: filename.to_owned(),
            name,
            identity: FileIdentity {
                _pin: Arc::new(file),
                identity: (metadata.dev(), metadata.ino()),
            },
        })
    }

    pub fn probe_params(&self, path: &str) -> crate::proto::services::v1::ConnectionParams {
        crate::proto::services::v1::ConnectionParams {
            driver_id: crate::config::SQLITE_DRIVER_ID.into(),
            host: path.to_owned(),
            properties: [
                ("existing_only".into(), "true".into()),
                ("read_only".into(), "true".into()),
                ("file_identity".into(), self.identity.property()),
            ]
            .into(),
            ..Default::default()
        }
    }
}

pub(crate) fn install_drop(widget: &impl IsA<gtk::Widget>, open: impl Fn(&[gio::File]) + 'static) {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    target.set_propagation_phase(gtk::PropagationPhase::Capture);
    target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gdk::FileList>() else {
            return false;
        };
        open(&files.files());
        true
    });
    widget.add_controller(target);
}
