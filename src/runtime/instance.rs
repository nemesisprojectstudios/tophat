// SPDX-License-Identifier: Apache-2.0

//! Keeps Roblox to one window: a second launch hands its link to the running
//! one, as Nightcap's external launch broker does.

use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
use super::local_stream::{LocalListener, LocalStream};
use crate::logger::{info, warn};

const TIMEOUT: Duration = Duration::from_secs(2);
const MAXIMUM_LINK: u64 = 4096;
const TAKEN: &str = "taken\n";

#[cfg(unix)]
type Name = Path;
#[cfg(windows)]
type Name = str;

/// One name for each user of the computer.
#[cfg(windows)]
fn socket() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let user: String = user.chars().filter(|c| c.is_alphanumeric()).collect();
    format!("tophat-links-{user}")
}

/// Only this user can enter the folder.
#[cfg(unix)]
fn socket() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|path| !path.is_empty());
    let folder = runtime.map(PathBuf::from);
    folder
        .unwrap_or_else(|| crate::paths::get().logs.clone())
        .join("tophat.sock")
}

/// Returns true if a running Roblox took the link, which may be empty.
fn hand_to(socket: &Name, link: &str) -> bool {
    #[cfg(windows)]
    let Ok(mut stream) = LocalStream::connect(socket, TIMEOUT) else {
        return false;
    };
    #[cfg(unix)]
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    #[cfg(unix)]
    {
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let _ = stream.set_write_timeout(Some(TIMEOUT));
    }
    let mut answer = String::new();
    stream.write_all(format!("{link}\n").as_bytes()).is_ok()
        && BufReader::new(stream).read_line(&mut answer).is_ok()
        && answer == TAKEN
}

/// Reads a link and answers. Anything else is dropped.
fn take(mut stream: impl Read + Write) -> Option<String> {
    let mut link = String::new();
    let read = BufReader::new((&mut stream).take(MAXIMUM_LINK)).read_line(&mut link);
    if read.is_err() || !link.ends_with('\n') {
        return None;
    }
    let _ = stream.write_all(TAKEN.as_bytes());
    Some(link.trim().to_string())
}

fn listen_at(socket: &Name, open: impl Fn(String) + Send + 'static) -> std::io::Result<()> {
    #[cfg(unix)]
    let listener = {
        // Nobody answered there, so it is a leftover.
        let _ = std::fs::remove_file(socket);
        UnixListener::bind(socket)?
    };
    #[cfg(windows)]
    let mut listener = LocalListener::bind(socket, TIMEOUT)?;
    std::thread::Builder::new()
        .name("tophat-links".to_string())
        .spawn(move || loop {
            #[cfg(unix)]
            let stream = listener.accept().map(|(stream, _)| {
                let _ = stream.set_read_timeout(Some(TIMEOUT));
                stream
            });
            #[cfg(windows)]
            let stream = listener.accept();
            match stream {
                Ok(stream) => {
                    if let Some(link) = take(stream) {
                        open(link);
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        })?;
    Ok(())
}

pub fn hand_over(link: &str) -> bool {
    hand_to(&socket(), link)
}

/// Takes links from later launches.
pub fn listen(open: impl Fn(String) + Send + 'static) {
    match listen_at(&socket(), open) {
        Ok(()) => {}
        Err(error) => warn(&format!(
            "Links from other programs will not open here: {error}"
        )),
    }
}

pub fn open(link: String) {
    if link.is_empty() {
        return;
    }
    info("Another program opened a game link");
    match super::links::check(&link) {
        Ok(()) => super::games::open_when_signed_in(link),
        Err(error) => warn(&format!("This link opens no game: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_hands_its_link_over() {
        let name = format!("tophat-{}.sock", std::process::id());
        #[cfg(unix)]
        let socket = std::env::temp_dir().join(name);
        #[cfg(windows)]
        let socket = name;
        assert!(!hand_to(&socket, "a"));
        // A leftover of a crash.
        #[cfg(unix)]
        drop(UnixListener::bind(&socket).unwrap());
        assert!(!hand_to(&socket, "a"));
        let (sender, links) = std::sync::mpsc::channel();
        listen_at(&socket, move |link| sender.send(link).unwrap()).unwrap();
        assert!(hand_to(&socket, "roblox://x"));
        assert!(hand_to(&socket, ""));
        assert_eq!(links.recv_timeout(TIMEOUT).unwrap(), "roblox://x");
        assert_eq!(links.recv_timeout(TIMEOUT).unwrap(), "");
        assert!(!hand_to(&socket, &"x".repeat(5000)));
        assert!(hand_to(&socket, "again"));
        #[cfg(unix)]
        std::fs::remove_file(&socket).unwrap();
    }
}
