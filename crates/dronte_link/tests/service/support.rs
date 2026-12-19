//! Shared helpers of the real named-pipe tests (unique test pipe names, never the user's).

#![allow(dead_code)]

use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use dronte_link::{
    error_codes, Attachment, DronteContext, Envelope, Environment, FocusContext, LinkConfig,
    LinkHost, LinkReply, LinkService, Message, NewChatRequest, QueryNotice, Target, UiCall,
};
use futures::StreamExt as _;

pub fn unique_pipe(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\dronte-link-test-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

pub type SharedHost = Arc<Mutex<FakeHost>>;

#[derive(Default)]
pub struct FakeHost {
    pub targets: Vec<Target>,
    pub attachments: Vec<(String, Attachment)>,
    pub new_chats: Vec<NewChatRequest>,
    pub contexts: Vec<DronteContext>,
    pub notices: Vec<QueryNotice>,
    pub focuses: Vec<Option<FocusContext>>,
}

struct DynHost(SharedHost);

impl LinkHost for DynHost {
    fn list_targets(&mut self) -> Vec<Target> {
        self.0.lock().unwrap().targets.clone()
    }

    fn send_attachment(&mut self, target: &str, attachment: Attachment) -> LinkReply {
        let mut host = self.0.lock().unwrap();
        host.attachments
            .push((target.to_string(), attachment.clone()));
        if attachment.environment == Environment::Production {
            return LinkReply::error(
                error_codes::PERMISSION_DENIED,
                "el usuario canceló el resultado de producción",
            );
        }
        LinkReply::ack("adjunto recibido en el borrador")
    }

    fn new_chat(&mut self, request: NewChatRequest) -> LinkReply {
        let mut host = self.0.lock().unwrap();
        host.new_chats.push(request);
        LinkReply::ack(format!("chat-{}", 42 + host.new_chats.len() - 1))
    }

    fn context_changed(&mut self, context: DronteContext) {
        self.0.lock().unwrap().contexts.push(context);
    }

    fn query_finished(&mut self, notice: QueryNotice) {
        self.0.lock().unwrap().notices.push(notice);
    }

    fn focus(&mut self, context: Option<FocusContext>) {
        self.0.lock().unwrap().focuses.push(context);
    }
}

/// Starts a UI-thread stand-in: awaits `UiCall`s on its own thread and dispatches them.
pub fn spawn_ui(rx: futures::channel::mpsc::UnboundedReceiver<UiCall>, host: SharedHost) {
    std::thread::spawn(move || {
        let mut rx = rx;
        let mut dyn_host = DynHost(host);
        while let Some(call) = futures::executor::block_on(rx.next()) {
            call.dispatch(&mut dyn_host);
        }
    });
}

pub fn start(tag: &str, host: SharedHost) -> LinkService {
    let server = unique_pipe(tag);
    let dronte = unique_pipe(&format!("{tag}-absent"));
    let service =
        LinkService::start(LinkConfig::with_pipes(server, dronte)).expect("server starts");
    let rx = service.take_calls().expect("calls channel");
    spawn_ui(rx, host);
    service
}

pub fn hello(id: &str, app: &str) -> Envelope {
    Envelope::new(
        id,
        Message::Hello {
            app: app.into(),
            version: "1.1.0".into(),
            pid: std::process::id(),
        },
    )
}

pub fn raw_client(path: &str) -> (File, BufReader<File>) {
    let read = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("connect raw client");
    let write = read.try_clone().expect("clone pipe handle");
    (write, BufReader::new(read))
}

pub fn raw_send(file: &mut File, line: &str) {
    file.write_all(line.as_bytes()).unwrap();
    file.write_all(b"\n").unwrap();
    file.flush().unwrap();
}

pub fn raw_receive(reader: &mut BufReader<File>) -> Envelope {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(!line.is_empty(), "server closed without replying");
    dronte_link::decode_line(&line).unwrap()
}

/// True when the server closed its end: EOF or a broken-pipe error.
pub fn raw_closed(reader: &mut BufReader<File>) -> bool {
    let mut rest = String::new();
    match reader.read_line(&mut rest) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => matches!(e.raw_os_error(), Some(109) | Some(233)),
    }
}

pub fn expect_error(envelope: Envelope, code: &str) {
    match envelope.kind {
        Message::Error { code: actual, .. } => assert_eq!(actual, code),
        other => panic!("expected error {code}, got {other:?}"),
    }
}
