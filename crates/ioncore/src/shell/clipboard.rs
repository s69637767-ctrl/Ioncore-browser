//! Asynchronous X11 CLIPBOARD service. A dedicated OS thread owns the X11
//! connection and selection window; the UI thread only exchanges commands and
//! fetched text through bounded channels.

use std::{
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use x11rb::{
    connection::Connection,
    protocol::xproto::{
        Atom, AtomEnum, CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
        SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass, change_property,
        convert_selection, create_window, delete_property, get_property, intern_atom, send_event,
        set_selection_owner,
    },
    rust_connection::RustConnection,
};

const COMMAND_QUEUE: usize = 16;
const EVENT_QUEUE: usize = 16;
const FETCH_TIMEOUT: Duration = Duration::from_millis(750);
const POLL_INTERVAL: Duration = Duration::from_millis(4);
const MAX_CLIPBOARD_BYTES: u32 = 1024 * 1024;

#[derive(Debug)]
pub enum ClipboardEvent {
    Fetched(Option<String>),
}

enum Command {
    Store { text: String },
    Fetch,
    Stop,
}

pub struct ClipboardService {
    commands: Option<SyncSender<Command>>,
    events: Receiver<ClipboardEvent>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardService {
    pub fn spawn() -> Self {
        let (commands, command_rx) = mpsc::sync_channel::<Command>(COMMAND_QUEUE);
        let (events_tx, events) = mpsc::sync_channel::<ClipboardEvent>(EVENT_QUEUE);
        let thread = thread::Builder::new()
            .name("ioncore-clipboard".into())
            .spawn(move || {
                if let Err(error) = run(command_rx, events_tx) {
                    tracing::warn!(%error, "X11 clipboard service stopped");
                }
            })
            .ok();
        Self {
            commands: Some(commands),
            events,
            thread,
        }
    }

    fn send(&self, command: Command) -> bool {
        self.commands
            .as_ref()
            .is_some_and(|sender| sender.try_send(command).is_ok())
    }

    pub fn store(&self, text: String) -> bool {
        self.send(Command::Store { text })
    }

    pub fn request_fetch(&self) -> bool {
        self.send(Command::Fetch)
    }

    pub fn poll(&self, limit: usize) -> Vec<ClipboardEvent> {
        let mut events = Vec::new();
        for _ in 0..limit {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        events
    }

    pub fn shutdown(&mut self) {
        if let Some(sender) = self.commands.take() {
            let _ = sender.try_send(Command::Stop);
            drop(sender);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ClipboardService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    text: Atom,
    string: Atom,
    property: Atom,
}

fn atom(conn: &RustConnection, name: &[u8]) -> Result<Atom, String> {
    intern_atom(conn, false, name)
        .map_err(|error| error.to_string())?
        .reply()
        .map(|reply| reply.atom)
        .map_err(|error| error.to_string())
}

fn load_atoms(conn: &RustConnection) -> Result<Atoms, String> {
    Ok(Atoms {
        clipboard: atom(conn, b"CLIPBOARD")?,
        utf8: atom(conn, b"UTF8_STRING")?,
        targets: atom(conn, b"TARGETS")?,
        text: atom(conn, b"TEXT")?,
        string: atom(conn, b"STRING")?,
        property: atom(conn, b"IONCORE_CLIPBOARD")?,
    })
}

struct PendingFetch {
    deadline: Instant,
}

fn answer_request(
    conn: &RustConnection,
    atoms: &Atoms,
    owned: &Option<String>,
    event: &SelectionRequestEvent,
) {
    let property = if event.property == x11rb::NONE {
        event.target
    } else {
        event.property
    };
    let mut reply_property = x11rb::NONE;
    if event.selection == atoms.clipboard
        && let Some(text) = owned.as_ref()
    {
        if event.target == atoms.targets {
            let targets = [
                atoms.targets,
                atoms.utf8,
                atoms.text,
                atoms.string,
                u32::from(AtomEnum::STRING),
            ];
            let mut data = Vec::with_capacity(targets.len() * 4);
            for target in targets {
                data.extend_from_slice(&target.to_ne_bytes());
            }
            if change_property(
                conn,
                PropMode::REPLACE,
                event.requestor,
                property,
                AtomEnum::ATOM,
                32,
                targets.len() as u32,
                &data,
            )
            .is_ok()
            {
                reply_property = property;
            }
        } else if event.target == atoms.utf8
            || event.target == atoms.text
            || event.target == atoms.string
            || event.target == Atom::from(AtomEnum::STRING)
        {
            let bytes = text.as_bytes();
            if let Ok(length) = u32::try_from(bytes.len())
                && change_property(
                    conn,
                    PropMode::REPLACE,
                    event.requestor,
                    property,
                    event.target,
                    8,
                    length,
                    bytes,
                )
                .is_ok()
            {
                reply_property = property;
            }
        }
    }
    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: event.time,
        requestor: event.requestor,
        selection: event.selection,
        target: event.target,
        property: reply_property,
    };
    let _ = send_event(conn, false, event.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

fn run(commands: Receiver<Command>, events: SyncSender<ClipboardEvent>) -> Result<(), String> {
    let (conn, screen_num) =
        x11rb::connect(None).map_err(|error| format!("connect X11 clipboard: {error}"))?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .map(|screen| screen.root)
        .ok_or("X11 screen missing")?;
    let window: Window = conn.generate_id().map_err(|error| error.to_string())?;
    create_window(
        &conn,
        0,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|error| error.to_string())?;
    let atoms = load_atoms(&conn)?;
    let _ = conn.flush();

    let mut owned: Option<String> = None;
    let mut pending: Option<PendingFetch> = None;
    let mut disconnected = false;
    loop {
        if !disconnected {
            loop {
                match commands.try_recv() {
                    Ok(Command::Store { text }) => {
                        if set_selection_owner(&conn, window, atoms.clipboard, x11rb::CURRENT_TIME)
                            .is_ok()
                        {
                            owned = Some(text);
                            let _ = conn.flush();
                        }
                    }
                    Ok(Command::Fetch) => {
                        pending = None;
                        if let Some(text) = owned.as_ref() {
                            let _ = events.try_send(ClipboardEvent::Fetched(Some(text.clone())));
                        } else {
                            let before = Instant::now();
                            if convert_selection(
                                &conn,
                                window,
                                atoms.clipboard,
                                atoms.utf8,
                                atoms.property,
                                x11rb::CURRENT_TIME,
                            )
                            .is_ok()
                            {
                                let _ = conn.flush();
                                pending = Some(PendingFetch {
                                    deadline: before + FETCH_TIMEOUT,
                                });
                            } else {
                                let _ = events.try_send(ClipboardEvent::Fetched(None));
                            }
                        }
                    }
                    Ok(Command::Stop) => break,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        } else if pending.is_none() && owned.is_none() {
            break;
        }

        if let Some(fetch) = pending.as_ref()
            && Instant::now() >= fetch.deadline
        {
            let _ = pending.take();
            let _ = events.try_send(ClipboardEvent::Fetched(None));
        }

        let mut handled_events = false;
        loop {
            match conn.poll_for_event() {
                Ok(Some(event)) => {
                    handled_events = true;
                    match event {
                        x11rb::protocol::Event::SelectionRequest(request) => {
                            answer_request(&conn, &atoms, &owned, &request);
                        }
                        x11rb::protocol::Event::SelectionClear(clear) => {
                            if clear.selection == atoms.clipboard {
                                owned = None;
                            }
                        }
                        x11rb::protocol::Event::SelectionNotify(notify)
                            if notify.requestor == window
                                && notify.selection == atoms.clipboard
                                && pending.take().is_some() =>
                        {
                            let text = if notify.property == x11rb::NONE {
                                None
                            } else {
                                get_property(
                                    &conn,
                                    false,
                                    window,
                                    notify.property,
                                    AtomEnum::ANY,
                                    0,
                                    MAX_CLIPBOARD_BYTES / 4,
                                )
                                .ok()
                                .and_then(|cookie| cookie.reply().ok())
                                .map(|reply| {
                                    let _ = delete_property(&conn, window, notify.property);
                                    String::from_utf8_lossy(&reply.value).into_owned()
                                })
                            };
                            let _ = events.try_send(ClipboardEvent::Fetched(text));
                        }
                        _ => {}
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "X11 clipboard event error");
                    break;
                }
            }
        }
        let _ = conn.flush();
        if !handled_events && pending.is_none() {
            thread::sleep(POLL_INTERVAL);
        } else if !handled_events {
            thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
}
