//! The packet-mod exports: every batch is read and passed on unchanged.

use std::cell::RefCell;

use mod_api::packet_mod::{
    Guest,
    cinnabar::extension::packet_relay::{Direction, Outbound, SessionIdentity, SessionPack},
};

use crate::flight::Flights;
use crate::log::{Log, Way, system_message};
use crate::wire::split_batch;

mod stdout {
    wit_bindgen::generate!({ path: "wit", world: "boldy:recorder/logging", generate_all });
}

/// Ticks (50 ms each) after the session starts before greeting the player, so the message
/// arrives once the world is on screen.
const GREETING_TICKS: u32 = 200;

#[derive(Default)]
struct Session {
    log: Log,
    flights: Flights,
    ticks: u32,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn flush(session: &mut Session) {
    for note in session.flights.take_notes() {
        session.log.note(note);
    }
    let lines = session.log.drain();
    if lines.is_empty() {
        return;
    }
    let stream = stdout::wasi::cli::stdout::get_stdout();
    for line in lines {
        let mut bytes = line.into_bytes();
        bytes.push(b'\n');
        if stream.blocking_write_and_flush(&bytes).is_err() {
            return;
        }
    }
}

/// Runs `f` on the session, if one has started.
fn with<T>(f: impl FnOnce(&mut Session) -> T) -> Option<T> {
    SESSION.with_borrow_mut(|session| session.as_mut().map(f))
}

struct Mod;

impl Guest for Mod {
    fn start(
        _: SessionIdentity,
        _client_data: String,
        _startup: Vec<u8>,
    ) -> Result<Vec<SessionPack>, String> {
        let mut session = Session::default();
        session.log.note(format!(
            "session start item-recorder v{}",
            env!("CARGO_PKG_VERSION")
        ));
        flush(&mut session);
        SESSION.with_borrow_mut(|slot| *slot = Some(session));
        Ok(Vec::new())
    }

    fn on_batch(direction: Direction, batch: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
        let way = match direction {
            Direction::FromServer => Way::FromServer,
            Direction::FromClient => Way::FromClient,
        };
        with(|session| {
            match split_batch(&batch) {
                Some(packets) => session.flights.batch(way, &packets),
                None => session
                    .log
                    .note(format!("unreadable {way:?} batch of {} bytes", batch.len())),
            }
            flush(session);
        });
        Ok(None)
    }

    fn tick() -> Result<Outbound, String> {
        let mut to_client = Vec::new();
        with(|session| {
            session.ticks = session.ticks.saturating_add(1);
            if session.ticks == GREETING_TICKS {
                system_message(
                    &mut to_client,
                    "§d[Item Recorder]§r §aON§r. Use an item and it is recorded in client.log.",
                );
            }
            for message in session.flights.take_messages() {
                system_message(&mut to_client, &format!("§d[Item Recorder]§r {message}"));
            }
            flush(session);
        });
        Ok(Outbound {
            to_client,
            to_server: Vec::new(),
        })
    }

    fn stop() {
        with(|session| {
            session.log.note("session end");
            flush(session);
        });
    }
}

mod_api::packet_mod::export_packet_mod!(Mod with_types_in mod_api::packet_mod);
