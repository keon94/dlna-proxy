//! Lets the app run only once. Starting it again asks the running one to open its window.

use anyhow::Result;

pub use platform::claim;

/// A named pipe that belongs to the first instance. Connecting to it is the whole message.
#[cfg(windows)]
mod platform {
    use super::*;
    use std::io::ErrorKind;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

    pub struct Instance {
        name: String,
        pipe: NamedPipeServer,
    }

    /// Returns `None` if the app is already running.
    pub async fn claim() -> Result<Option<Instance>> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        claim_name(format!(r"\\.\pipe\dlna-proxy-tray-{user}"))
    }

    pub(super) fn claim_name(name: String) -> Result<Option<Instance>> {
        match ServerOptions::new().first_pipe_instance(true).create(&name) {
            Ok(pipe) => Ok(Some(Instance { name, pipe })),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                // Taken. If it can't be reached, e.g. because it runs as administrator, leave it alone.
                let _ = ClientOptions::new().open(&name);
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    impl Instance {
        /// Wait until the app is started again.
        pub async fn asked_to_open(&mut self) -> Result<()> {
            self.pipe.connect().await?;
            // Each connection uses up a pipe. Make the next one first, so that the name stays taken.
            self.pipe = ServerOptions::new().create(&self.name)?;
            Ok(())
        }
    }
}

/// A socket in the user's runtime folder. Connecting to it is the whole message.
#[cfg(unix)]
mod platform {
    use super::*;
    use std::{env, fs, io::ErrorKind, path::PathBuf};
    use tokio::net::{UnixListener, UnixStream};

    pub struct Instance {
        path: PathBuf,
        listener: UnixListener,
    }

    /// Returns `None` if the app is already running.
    pub async fn claim() -> Result<Option<Instance>> {
        let folder = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .or_else(|| crate::settings_file::default_path()?.parent().map(PathBuf::from))
            .ok_or_else(|| anyhow::anyhow!("No folder for the app's socket"))?;
        fs::create_dir_all(&folder)?;
        claim_path(folder.join("dlna-proxy-tray.socket")).await
    }

    pub(super) async fn claim_path(path: PathBuf) -> Result<Option<Instance>> {
        match UnixListener::bind(&path) {
            Ok(listener) => Ok(Some(Instance { path, listener })),
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                if UnixStream::connect(&path).await.is_ok() {
                    return Ok(None);
                }
                // Nobody listens: left over from an instance that was killed
                fs::remove_file(&path)?;
                let listener = UnixListener::bind(&path)?;
                Ok(Some(Instance { path, listener }))
            }
            Err(e) => Err(e.into()),
        }
    }

    impl Instance {
        /// Wait until the app is started again.
        pub async fn asked_to_open(&mut self) -> Result<()> {
            self.listener.accept().await?;
            Ok(())
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_second_start_opens_the_first() {
        let id = format!("dlna-proxy-instance-test-{}", std::process::id());
        #[cfg(windows)]
        let claim = || async { platform::claim_name(format!(r"\\.\pipe\{id}")).unwrap() };
        #[cfg(unix)]
        let claim = || async { platform::claim_path(std::env::temp_dir().join(&id)).await.unwrap() };

        let mut first = claim().await.expect("nothing else is running");
        for _ in 0..3 {
            assert!(claim().await.is_none());
            tokio::time::timeout(Duration::from_secs(5), first.asked_to_open())
                .await
                .expect("not asked to open")
                .unwrap();
        }
        drop(first);
        // Windows frees the name a moment later
        let freed = async {
            while claim().await.is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), freed).await.expect("still taken");
    }
}
