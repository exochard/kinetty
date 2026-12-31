//! Questions to a disk that may never answer, as one on a server that is gone.
//! Each is asked on a thread of its own, so the keys go on meanwhile.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// How long somebody waits for the answer.
#[derive(Clone, Copy, PartialEq)]
pub enum Patience {
    /// It is only shown, while somebody types. Nothing below a place that is
    /// still silent is asked again.
    Look,
    /// Somebody wants a file there. A disk may have to start turning.
    Save,
}

impl Patience {
    fn time(self) -> Duration {
        match self {
            Patience::Look => Duration::from_millis(300),
            // Less than the five seconds after which the rescue ends a player
            // that does not hear a signal.
            Patience::Save => Duration::from_secs(4),
        }
    }
}

/// How long a look at any place takes at most while another is silent. The next
/// letter of a name there may look like a new place.
const WARY: Duration = Duration::from_millis(100);

/// Remembers the places that have not answered yet.
#[derive(Default)]
pub struct Disk {
    silent: RefCell<Vec<(PathBuf, mpsc::Receiver<()>)>>,
}

impl Disk {
    /// The answer to a question about `place`, if it comes in time.
    pub fn ask<T: Send + 'static>(
        &self,
        place: PathBuf,
        patience: Patience,
        question: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let mut silent = self.silent.borrow_mut();
        // Its thread hangs up when it is done.
        silent.retain(|(_, asked)| matches!(asked.try_recv(), Err(mpsc::TryRecvError::Empty)));
        if patience == Patience::Look && silent.iter().any(|(other, _)| place.starts_with(other)) {
            return None;
        }
        let (tell, answer) = mpsc::channel();
        let (asks, asked) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("disk".into())
            .spawn(move || {
                let _asks = asks;
                let _ = tell.send(question());
            })
            .ok()?;
        let wary = patience == Patience::Look && !silent.is_empty();
        let answer = answer.recv_timeout(if wary { WARY } else { patience.time() }).ok();
        if answer.is_none() {
            silent.push((place, asked));
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_silent_place_is_waited_for_once_and_asked_again_when_it_is_back() {
        let disk = Disk::default();
        let (back, gone) = mpsc::channel::<()>();
        let ask = |place: &str| disk.ask(place.into(), Patience::Look, || 1);
        // A busy machine may take a while to start a thread.
        let start = Instant::now();
        let comes = |place: &str| {
            while ask(place).is_none() {
                assert!(start.elapsed() < Duration::from_secs(20), "{place}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let hangs = move || gone.recv().map_or(1, |()| 1);
        assert_eq!(disk.ask("/far/gone".into(), Patience::Look, hangs), None);
        for place in ["/far/gone", "/far/gone/below/it"] {
            let asked = disk.ask(place.into(), Patience::Look, || panic!("asked again"));
            assert_eq!(asked, None::<()>);
            assert_eq!(disk.silent.borrow().len(), 1);
        }
        // What only begins like it is another place.
        comes("/far/gone2");
        comes("/far");
        // Whoever wants a file there asks all the same.
        assert_eq!(disk.ask("/far/gone".into(), Patience::Save, || 2), Some(2));
        back.send(()).unwrap();
        comes("/far/gone");
    }
}
