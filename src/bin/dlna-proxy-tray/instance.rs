//! Lets the app run only once. Starting it again asks the running one to open its window.

use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

pub use platform::Instance;

/// What another start of the app wants from the running one.
#[derive(Debug, PartialEq)]
pub enum Request {
    Open,
    Quit,
}

/// Asks to quit. Connecting without saying anything asks to open the window.
const QUIT: &[u8; 4] = b"quit";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
const QUIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns `None` if the app is already running, which then opens its window.
pub async fn claim() -> Result<Option<Instance>> {
    platform::claim(platform::address()?).await
}

/// Make the running app quit, if there is one, and wait until it has.
pub async fn quit_running() -> Result<()> {
    let Some(mut running) = platform::connect(&platform::address()?).await? else {
        return Ok(());
    };
    running.write_all(QUIT).await?;
    // The connection ends along with the app, on Windows with an error
    let _ = timeout(QUIT_TIMEOUT, running.read_to_end(&mut Vec::new()))
        .await
        .context("The running app doesn't quit")?;
    Ok(())
}

async fn receive(mut connection: impl AsyncRead + AsyncWrite + Unpin) -> Request {
    let mut message = [0; QUIT.len()];
    match timeout(REQUEST_TIMEOUT, connection.read_exact(&mut message)).await {
        Ok(Ok(_)) if message == *QUIT => {
            // Left for the system to close when the app has exited, see `quit_running`
            std::mem::forget(connection);
            Request::Quit
        }
        _ => Request::Open,
    }
}

/// A named pipe that belongs to the first instance.
#[cfg(windows)]
mod platform {
    use super::*;
    use std::{io::ErrorKind, mem};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

    pub struct Instance {
        name: String,
        pipe: NamedPipeServer,
    }

    pub fn address() -> Result<String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        Ok(format!(r"\\.\pipe\dlna-proxy-tray-{user}"))
    }

    pub async fn connect(name: &String) -> Result<Option<NamedPipeClient>> {
        match ClientOptions::new().open(name) {
            Ok(pipe) => Ok(Some(pipe)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn claim(name: String) -> Result<Option<Instance>> {
        match ServerOptions::new().first_pipe_instance(true).create(&name) {
            Ok(pipe) => Ok(Some(Instance { name, pipe })),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                // Taken. If it can't be reached, e.g. because it runs as administrator, leave it alone.
                let _ = connect(&name).await;
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    impl Instance {
        /// Wait until the app is started again.
        pub async fn next_request(&mut self) -> Result<Request> {
            self.pipe.connect().await?;
            // Each connection uses up a pipe. Make the next one first, so that the name stays taken.
            let next = ServerOptions::new().create(&self.name)?;
            Ok(receive(mem::replace(&mut self.pipe, next)).await)
        }
    }
}

/// A socket in the user's runtime folder.
#[cfg(unix)]
mod platform {
    use super::*;
    use std::{env, fs, io::ErrorKind, path::PathBuf};
    use tokio::net::{UnixListener, UnixStream};

    pub struct Instance {
        path: PathBuf,
        listener: UnixListener,
    }

    pub fn address() -> Result<PathBuf> {
        let folder = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .or_else(|| crate::settings_file::default_path()?.parent().map(PathBuf::from))
            .context("No folder for the app's socket")?;
        fs::create_dir_all(&folder)?;
        Ok(folder.join("dlna-proxy-tray.socket"))
    }

    pub async fn connect(path: &PathBuf) -> Result<Option<UnixStream>> {
        match UnixStream::connect(path).await {
            Ok(stream) => Ok(Some(stream)),
            // The latter if it is left over from an instance that was killed
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn claim(path: PathBuf) -> Result<Option<Instance>> {
        match UnixListener::bind(&path) {
            Ok(listener) => Ok(Some(Instance { path, listener })),
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                if connect(&path).await?.is_some() {
                    return Ok(None);
                }
                fs::remove_file(&path)?;
                let listener = UnixListener::bind(&path)?;
                Ok(Some(Instance { path, listener }))
            }
            Err(e) => Err(e.into()),
        }
    }

    impl Instance {
        /// Wait until the app is started again.
        pub async fn next_request(&mut self) -> Result<Request> {
            let (stream, _) = self.listener.accept().await?;
            Ok(receive(stream).await)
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

    #[tokio::test]
    async fn a_second_start_reaches_the_first() {
        let id = format!("dlna-proxy-instance-test-{}", std::process::id());
        #[cfg(windows)]
        let address = format!(r"\\.\pipe\{id}");
        #[cfg(unix)]
        let address = std::env::temp_dir().join(&id);
        let claim = || async { platform::claim(address.clone()).await.unwrap() };
        let connect = || async { platform::connect(&address).await.unwrap() };

        assert!(connect().await.is_none());
        let mut first = claim().await.expect("nothing else is running");
        for _ in 0..3 {
            assert!(claim().await.is_none());
            assert_eq!(first.next_request().await.unwrap(), Request::Open);
        }

        let mut second = connect().await.expect("running");
        second.write_all(QUIT).await.unwrap();
        assert_eq!(first.next_request().await.unwrap(), Request::Quit);
        drop(first);

        // Windows frees the name a moment later, and only once the asking side has let go too
        drop(second);
        #[cfg(unix)]
        assert!(claim().await.is_some());
    }
}
