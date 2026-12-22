// SPDX-License-Identifier: Apache-2.0

//! Keeps Roblox to one window: a second launch hands its link to the running
//! one, as Nightcap's external launch broker does.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::logger::{info, warn};

const TIMEOUT: Duration = Duration::from_secs(2);
const MAXIMUM_LINK: u64 = 4096;
const TAKEN: &str = "taken\n";

/// Only this user can enter the folder.
fn socket() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|path| !path.is_empty());
    let folder = runtime.map(PathBuf::from);
    folder
        .unwrap_or_else(|| crate::paths::get().logs.clone())
        .join("tophat.sock")
}

/// Returns true if a running Roblox took the link, which may be empty.
fn hand_to(socket: &Path, link: &str) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let mut answer = String::new();
    stream.write_all(format!("{link}\n").as_bytes()).is_ok()
        && BufReader::new(stream).read_line(&mut answer).is_ok()
        && answer == TAKEN
}

fn listen_at(socket: &Path, open: impl Fn(String) + Send + 'static) -> std::io::Result<()> {
    // Nobody answered there, so it is a leftover.
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    std::thread::Builder::new()
        .name("tophat-links".to_string())
        .spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(TIMEOUT));
                let mut link = String::new();
                let read = BufReader::new((&stream).take(MAXIMUM_LINK)).read_line(&mut link);
                if read.is_err() || !link.ends_with('\n') {
                    continue;
                }
                let _ = stream.write_all(TAKEN.as_bytes());
                open(link.trim().to_string());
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
        let socket = std::env::temp_dir().join(format!("tophat-{}.sock", std::process::id()));
        assert!(!hand_to(&socket, "a"));
        // A leftover of a crash.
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
        std::fs::remove_file(&socket).unwrap();
    }
}
