use super::{filesystem, validate_size, DriverError};
use crate::models::database_driver::DriverFileSelection;
use std::{fs::File, path::Path, sync::Mutex};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Selection(Mutex<Option<Session>>);

struct Session {
    window: String,
    ticket: Uuid,
    source: Option<Source>,
}

pub(super) struct Source {
    pub file: File,
    identity: filesystem::FileIdentity,
}

impl Source {
    fn open(path: &Path, app_data: &Path) -> Result<Self, DriverError> {
        let (file, normalized) = filesystem::open_source(path)?;
        let app_data = filesystem::normalized_directory(app_data)?;
        if filesystem::inside(&normalized, &app_data) {
            return Err(DriverError::InvalidPath);
        }
        let identity = filesystem::single_link_identity(&file)?;
        validate_size(file.metadata()?.len())?;
        Ok(Self { file, identity })
    }

    pub fn validate(&self) -> Result<(), DriverError> {
        if filesystem::single_link_identity(&self.file)? != self.identity {
            return Err(DriverError::InvalidPath);
        }
        Ok(())
    }
}

impl Selection {
    pub fn begin(&self, window: &str) -> Result<Uuid, DriverError> {
        let ticket = Uuid::new_v4();
        *self.0.lock().map_err(|_| DriverError::Busy)? = Some(Session {
            window: window.into(),
            ticket,
            source: None,
        });
        Ok(ticket)
    }

    pub fn finish(
        &self,
        window: &str,
        ticket: Uuid,
        path: Option<&Path>,
        app_data: &Path,
    ) -> Result<Option<DriverFileSelection>, DriverError> {
        let selected = path
            .map(|path| {
                let source = Source::open(path, app_data)?;
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or(DriverError::InvalidPath)?;
                Ok::<_, DriverError>((source, name.to_owned()))
            })
            .transpose();
        let mut current = self.0.lock().map_err(|_| DriverError::Busy)?;
        if !current.as_ref().is_some_and(|session| {
            session.window == window && session.ticket == ticket && session.source.is_none()
        }) {
            return Err(DriverError::FileSelectionRequired);
        }
        match selected {
            Ok(Some((source, name))) => {
                *current = Some(Session {
                    window: window.into(),
                    ticket,
                    source: Some(source),
                });
                Ok(Some(DriverFileSelection {
                    ticket: ticket.to_string(),
                    name,
                }))
            }
            other => {
                *current = None;
                other.map(|_| None)
            }
        }
    }

    pub fn clear(&self, window: &str, other_window: bool) -> Result<(), DriverError> {
        let mut current = self.0.lock().map_err(|_| DriverError::Busy)?;
        if current
            .as_ref()
            .is_some_and(|session| (session.window != window) == other_window)
        {
            *current = None;
        }
        Ok(())
    }

    pub fn lose_focus(&self, window: &str) -> Result<(), DriverError> {
        let mut current = self.0.lock().map_err(|_| DriverError::Busy)?;
        // 原生选择框也会让父窗口失焦。仅撤销已经签发的票据。
        if current
            .as_ref()
            .is_some_and(|session| session.window == window && session.source.is_some())
        {
            *current = None;
        }
        Ok(())
    }

    pub fn take(&self, window: &str, ticket: &str) -> Result<Source, DriverError> {
        let ticket = Uuid::parse_str(ticket).map_err(|_| DriverError::FileSelectionRequired)?;
        let mut current = self.0.lock().map_err(|_| DriverError::Busy)?;
        if !current
            .as_ref()
            .is_some_and(|session| session.window == window && session.ticket == ticket)
        {
            return Err(DriverError::FileSelectionRequired);
        }
        // 每次匹配的导入尝试都消耗票据，包括参数、摘要和写入失败。
        current
            .take()
            .and_then(|session| session.source)
            .ok_or(DriverError::FileSelectionRequired)
    }
}
