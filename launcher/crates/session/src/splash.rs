//! The handoff from the boot splash. On a card with it, `gizlet-splash`
//! draws on the LCD from early boot and listens on [`SOCKET`]. The Launcher
//! connects as it starts, which tells the splash that a Launcher is on its
//! way, and right before it opens the display it sends `finish`: the splash
//! plays its last beat into black, clears the screen and closes the
//! connection. Without a splash (a later start, an older card, a computer)
//! there is nothing to connect to and nothing to wait for; off Unix, as in
//! the Windows desktop Launcher, there never is one.

use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use std::{
    io::{ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    time::Instant,
};

/// The splash's socket (see services/splash/splash.c).
pub const SOCKET: &str = "/run/gizlet-splash.sock";
/// The longest the Launcher waits for the splash to finish.
pub const FINISH_WAIT: Duration = Duration::from_millis(800);

/// A connection to a running boot splash.
#[cfg(unix)]
pub struct Splash(UnixStream);

/// Off Unix there is no boot splash to connect to.
#[cfg(not(unix))]
pub struct Splash(std::convert::Infallible);

#[cfg(not(unix))]
impl Splash {
    pub fn connect(_socket: &Path) -> Option<Splash> {
        None
    }

    pub fn begin_finish(&mut self) -> bool {
        match self.0 {}
    }

    pub fn wait_finish(self, _wait: Duration) -> bool {
        match self.0 {}
    }

    pub fn finish(self, _wait: Duration) -> bool {
        match self.0 {}
    }
}

#[cfg(unix)]
impl Splash {
    /// Connects to the splash at `socket`, if one runs.
    pub fn connect(socket: &Path) -> Option<Splash> {
        UnixStream::connect(socket).ok().map(Splash)
    }

    /// Tells the splash to begin its Beat 3 fade-to-black without blocking yet.
    /// Returns `false` if the splash has already gone away.
    pub fn begin_finish(&mut self) -> bool {
        self.0.write_all(b"finish\n").is_ok()
    }

    /// Waits for a splash that was told to finish via [`Self::begin_finish`]
    /// until the screen is black, at most `wait`.
    pub fn wait_finish(mut self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut buffer = [0u8; 64];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.0.set_read_timeout(Some(left)).is_err() {
                return false;
            }
            match self.0.read(&mut buffer) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return false,
                // A reset connection: the splash is gone.
                Err(_) => return true,
            }
        }
    }

    /// Asks the splash to finish and waits until the screen is black, at most
    /// `wait`. Returns whether it finished in time.
    pub fn finish(mut self, wait: Duration) -> bool {
        if !self.begin_finish() {
            // It went away already, leaving the screen black.
            return true;
        }
        self.wait_finish(wait)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;
    use std::thread;

    /// A fresh socket path; short, as socket paths are limited.
    fn socket(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("gz-splash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn no_splash_no_connection() {
        let path = socket("none");
        assert!(Splash::connect(&path).is_none());
    }

    #[test]
    fn finish_waits_for_the_splash_to_close() {
        let path = socket("finish");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&stream).read_line(&mut line).unwrap();
            // Beat 3 takes a while before the connection closes.
            thread::sleep(Duration::from_millis(100));
            line
        });
        let splash = Splash::connect(&path).unwrap();
        let started = Instant::now();
        assert!(splash.finish(Duration::from_secs(5)));
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(server.join().unwrap(), "finish\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn finish_gives_up_after_the_wait() {
        let path = socket("slow");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_millis(600));
            drop(stream);
        });
        let splash = Splash::connect(&path).unwrap();
        let started = Instant::now();
        assert!(!splash.finish(Duration::from_millis(150)));
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(150) && waited < Duration::from_millis(550), "{waited:?}");
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
