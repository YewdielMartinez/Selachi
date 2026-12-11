//! Voice dictation for the composer. A small state machine ([`Dictation`]) drives a
//! [`Recognizer`]; the Windows one uses `Windows.Media.SpeechRecognition` (continuous dictation,
//! es-MX → es-ES → system language). When that API is not available or not permitted the machine
//! falls back to the built-in Windows voice typing (`Win+H`), with a hint. Nothing runs while idle.

use futures::channel::mpsc::{UnboundedSender, unbounded};

use super::*;

/// The hint shown when the WinRT recognizer could not be used and `Win+H` is driving the dictation.
pub const FALLBACK_HINT: &str = "Usando dictado de Windows (Win+H)";

/// Recording or not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceState {
    #[default]
    Idle,
    Recording,
}

/// What a recognizer reports to the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceEvent {
    /// The audio session is running.
    Started,
    /// An interim (still changing) hypothesis. Shown greyed; never inserted.
    Interim(String),
    /// A finished phrase: insert it at the caret.
    Final(String),
    /// The WinRT API was unavailable: the composer switches to `Win+H`.
    Fallback,
    /// The recognizer failed (`String` is a user-facing reason). The WinRT backend reports a
    /// fallback instead, but a backend may use it.
    #[allow(dead_code)]
    Failed(String),
    /// A normal stop finished.
    Stopped,
}

/// What a state transition asks the view to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceEffect {
    /// Text to insert at the caret.
    pub commit: Option<String>,
    /// A one-line hint to show above the field.
    pub hint: Option<String>,
}

/// How the dictation form drives the OS. Implementations must be `Send`: they run off the UI thread.
pub trait Recognizer: Send {
    /// Starts listening; events go to `out`. Returns an error when it cannot start at all.
    fn start(&mut self, out: UnboundedSender<VoiceEvent>) -> Result<(), String>;
    /// Asks the recognizer to stop (idempotent).
    fn stop(&mut self);
}

/// The dictation state machine: no GPUI in here, so it can be tested with a fake recognizer.
pub struct Dictation<R: Recognizer> {
    recognizer: R,
    out: UnboundedSender<VoiceEvent>,
    state: VoiceState,
    interim: Option<String>,
    fallback: bool,
}

impl<R: Recognizer> Dictation<R> {
    pub fn new(recognizer: R, out: UnboundedSender<VoiceEvent>) -> Self {
        Self {
            recognizer,
            out,
            state: VoiceState::Idle,
            interim: None,
            fallback: false,
        }
    }

    #[cfg(test)]
    pub fn state(&self) -> VoiceState {
        self.state
    }

    pub fn is_recording(&self) -> bool {
        self.state == VoiceState::Recording
    }

    /// The WinRT API was unavailable and `Win+H` is being used.
    pub fn is_fallback(&self) -> bool {
        self.fallback
    }

    pub fn interim(&self) -> Option<&str> {
        self.interim.as_deref()
    }

    /// Starts listening. `hint` carries the reason when it could not start.
    pub fn start(&mut self) -> VoiceEffect {
        if self.state == VoiceState::Recording {
            return VoiceEffect::default();
        }
        self.state = VoiceState::Recording;
        self.interim = None;
        self.fallback = false;
        match self.recognizer.start(self.out.clone()) {
            Ok(()) => VoiceEffect::default(),
            Err(reason) => {
                self.state = VoiceState::Idle;
                VoiceEffect {
                    hint: Some(format!("No se pudo iniciar el dictado: {reason}")),
                    ..VoiceEffect::default()
                }
            }
        }
    }

    /// Stops listening and reports whether the caller must also toggle `Win+H`.
    pub fn stop(&mut self) -> bool {
        let was_fallback = self.fallback;
        self.recognizer.stop();
        self.state = VoiceState::Idle;
        self.interim = None;
        self.fallback = false;
        was_fallback
    }

    /// Applies one recognizer event.
    pub fn on_event(&mut self, event: VoiceEvent) -> VoiceEffect {
        match event {
            VoiceEvent::Started => {
                if self.state == VoiceState::Recording {
                    self.interim = None;
                }
                VoiceEffect::default()
            }
            VoiceEvent::Interim(text) => {
                self.interim = (!text.trim().is_empty()).then_some(text);
                VoiceEffect::default()
            }
            VoiceEvent::Final(text) => {
                self.interim = None;
                if text.trim().is_empty() {
                    VoiceEffect::default()
                } else {
                    VoiceEffect {
                        commit: Some(text),
                        ..VoiceEffect::default()
                    }
                }
            }
            VoiceEvent::Fallback => {
                self.state = VoiceState::Recording;
                self.fallback = true;
                VoiceEffect {
                    hint: Some(FALLBACK_HINT.to_string()),
                    ..VoiceEffect::default()
                }
            }
            VoiceEvent::Failed(reason) => {
                self.state = VoiceState::Idle;
                self.interim = None;
                VoiceEffect {
                    hint: Some(reason),
                    ..VoiceEffect::default()
                }
            }
            VoiceEvent::Stopped => {
                // After a fallback the worker has exited but Windows voice typing keeps listening
                // until the user stops it; keep the button on until then.
                if !self.fallback {
                    self.state = VoiceState::Idle;
                    self.interim = None;
                }
                VoiceEffect::default()
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Windows backend
// ---------------------------------------------------------------------------------------------

/// The recognizer the composer uses.
#[derive(Default)]
pub struct WindowsRecognizer {
    #[cfg(windows)]
    inner: win::Worker,
}

impl Recognizer for WindowsRecognizer {
    fn start(&mut self, out: UnboundedSender<VoiceEvent>) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner.start(out)
        }
        #[cfg(not(windows))]
        {
            let _ = out;
            Err("el dictado solo está disponible en Windows".to_string())
        }
    }

    fn stop(&mut self) {
        #[cfg(windows)]
        self.inner.stop();
    }
}

/// Sends the built-in Windows voice typing shortcut (`Win+H`) to the focused window.
pub fn send_win_h() {
    #[cfg(windows)]
    win::send_win_h();
}

#[cfg(windows)]
mod win {
    use std::sync::mpsc::{Receiver, Sender, channel};

    use futures::channel::mpsc::UnboundedSender;
    use windows::Globalization::Language;
    use windows::Media::SpeechRecognition::{
        SpeechContinuousRecognitionSession, SpeechRecognitionResultStatus,
        SpeechRecognitionScenario, SpeechRecognitionTopicConstraint, SpeechRecognizer,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VIRTUAL_KEY, VK_H, VK_LWIN,
    };
    use windows::core::HSTRING;

    use super::VoiceEvent;

    enum Command {
        Stop,
    }

    /// Owns the worker thread: `stop` only asks it to finish, it never joins on the UI thread.
    #[derive(Default)]
    pub struct Worker {
        cmd: Option<Sender<Command>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Worker {
        pub fn start(&mut self, out: UnboundedSender<VoiceEvent>) -> Result<(), String> {
            let (tx, rx) = channel::<Command>();
            let handle = std::thread::Builder::new()
                .name("selachi-dictation".into())
                .spawn(move || run_worker(out, rx))
                .map_err(|e| e.to_string())?;
            self.cmd = Some(tx);
            self.thread = Some(handle);
            Ok(())
        }

        pub fn stop(&mut self) {
            if let Some(tx) = self.cmd.take() {
                let _ = tx.send(Command::Stop);
            }
            // Dropping the handle detaches the thread; it exits on its own after StopAsync.
            self.thread.take();
        }
    }

    fn err(e: windows::core::Error) -> String {
        e.message()
    }

    fn run_worker(out: UnboundedSender<VoiceEvent>, rx: Receiver<Command>) {
        match listen(&out, &rx) {
            Ok(()) => {
                let _ = out.unbounded_send(VoiceEvent::Stopped);
            }
            Err(reason) => {
                // The WinRT path did not work: the composer falls back to Win+H. The reason is
                // only logged at debug level (it is technical, not user-facing).
                log::debug!("dictado WinRT no disponible: {reason}");
                let _ = out.unbounded_send(VoiceEvent::Fallback);
            }
        }
    }

    fn listen(out: &UnboundedSender<VoiceEvent>, rx: &Receiver<Command>) -> Result<(), String> {
        // WinRT needs the worker thread in an apartment before any activation.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let recognizer = create_recognizer()?;
        let constraint = SpeechRecognitionTopicConstraint::Create(
            SpeechRecognitionScenario::Dictation,
            &HSTRING::from("dictado"),
        )
        .map_err(err)?;
        recognizer
            .Constraints()
            .map_err(err)?
            .Append(&constraint)
            .map_err(err)?;
        let compiled = recognizer
            .CompileConstraintsAsync()
            .map_err(err)?
            .get()
            .map_err(err)?;
        if compiled.Status().map_err(err)? != SpeechRecognitionResultStatus::Success {
            return Err(
                "el idioma de dictado no está instalado o falta el permiso de micrófono".into(),
            );
        }
        let session = recognizer.ContinuousRecognitionSession().map_err(err)?;

        let finals = out.clone();
        let result_handler = windows::Foundation::TypedEventHandler::new(
            move |_sender: windows::core::Ref<'_, SpeechContinuousRecognitionSession>,
                  args: windows::core::Ref<'_, windows::Media::SpeechRecognition::SpeechContinuousRecognitionResultGeneratedEventArgs>| {
                let args = args.ok()?;
                let result = args.Result()?;
                let text = result.Text()?.to_string_lossy();
                if !text.trim().is_empty() {
                    let _ = finals.unbounded_send(VoiceEvent::Final(text));
                }
                Ok(())
            },
        );
        session.ResultGenerated(&result_handler).map_err(err)?;

        let interims = out.clone();
        let hypothesis_handler = windows::Foundation::TypedEventHandler::new(
            move |_sender: windows::core::Ref<'_, SpeechRecognizer>,
                  args: windows::core::Ref<
                '_,
                windows::Media::SpeechRecognition::SpeechRecognitionHypothesisGeneratedEventArgs,
            >| {
                let args = args.ok()?;
                let text = args.Hypothesis()?.Text()?.to_string_lossy();
                let _ = interims.unbounded_send(VoiceEvent::Interim(text));
                Ok(())
            },
        );
        recognizer
            .HypothesisGenerated(&hypothesis_handler)
            .map_err(err)?;

        session.StartAsync().map_err(err)?.get().map_err(err)?;
        let _ = out.unbounded_send(VoiceEvent::Started);

        // Blocks the worker (never the UI) until `stop` is asked for or the sender is dropped.
        let _ = rx.recv();
        let _ = stop_session(&session);

        // Keep the recognizer and the handlers alive for as long as the session runs.
        drop((recognizer, constraint, result_handler, hypothesis_handler));
        Ok(())
    }

    fn stop_session(session: &SpeechContinuousRecognitionSession) -> Result<(), String> {
        session.StopAsync().map_err(err)?.get().map_err(err)
    }

    fn create_recognizer() -> Result<SpeechRecognizer, String> {
        let mut last = String::new();
        for tag in ["es-MX", "es-ES"] {
            let language = match Language::CreateLanguage(&HSTRING::from(tag)) {
                Ok(l) => l,
                Err(e) => {
                    last = e.message();
                    continue;
                }
            };
            match SpeechRecognizer::Create(&language) {
                Ok(r) => return Ok(r),
                Err(e) => last = e.message(),
            }
        }
        match SpeechRecognizer::new() {
            Ok(r) => Ok(r),
            Err(e) => Err(if last.is_empty() { e.message() } else { last }),
        }
    }

    fn key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn send_win_h() {
        let inputs = [
            key(VK_LWIN, KEYBD_EVENT_FLAGS(0)),
            key(VK_H, KEYBD_EVENT_FLAGS(0)),
            key(VK_H, KEYEVENTF_KEYUP),
            key(VK_LWIN, KEYEVENTF_KEYUP),
        ];
        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Composer glue
// ---------------------------------------------------------------------------------------------

/// The text the user is dictating, greyed above the field until the phrase is final.
impl Composer {
    pub(crate) fn voice_recording(&self) -> bool {
        self.voice.as_ref().is_some_and(|d| d.is_recording())
    }

    /// Clicking the mic: start listening, or stop.
    pub(crate) fn toggle_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.voice.is_some() {
            self.stop_voice(cx);
        } else {
            self.start_voice(window, cx);
        }
    }

    fn start_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Keep the field focused: the `Win+H` fallback types into whatever has the focus.
        self.focus(window, cx);
        let (tx, rx) = unbounded();
        let mut dictation = Dictation::new(WindowsRecognizer::default(), tx);
        let effect = dictation.start();
        if let Some(hint) = effect.hint {
            self.notice = Some(hint.into());
            cx.notify();
            return;
        }
        self.voice_interim = None;
        self.voice = Some(dictation);
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let mut rx = rx;
            while let Some(event) = rx.next().await {
                if this
                    .update(cx, |c, cx| c.on_voice_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn stop_voice(&mut self, cx: &mut Context<Self>) {
        if let Some(dictation) = self.voice.as_mut()
            && dictation.stop()
        {
            send_win_h();
        }
        self.voice = None;
        self.voice_interim = None;
        cx.notify();
    }

    fn on_voice_event(&mut self, event: VoiceEvent, cx: &mut Context<Self>) {
        let (effect, interim, fallback, recording) = match self.voice.as_mut() {
            Some(dictation) => {
                let effect = dictation.on_event(event);
                (
                    effect,
                    dictation.interim().map(str::to_string),
                    dictation.is_fallback(),
                    dictation.is_recording(),
                )
            }
            None => return,
        };
        self.voice_interim = interim.map(SharedString::from);
        if fallback {
            send_win_h();
        }
        if let Some(text) = effect.commit {
            self.insert_dictated(&text, cx);
        }
        if let Some(hint) = effect.hint {
            self.notice = Some(hint.into());
        }
        if !recording && !fallback {
            self.voice = None;
        }
        cx.notify();
    }

    /// Inserts a finished phrase at the caret, separating it from the text already there.
    fn insert_dictated(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.field.update(cx, |field, cx| {
            let needs_space = field
                .text()
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
            let insert = if needs_space {
                format!(" {text}")
            } else {
                text.to_string()
            };
            field.insert(&insert, cx);
        });
    }

    /// The greyed interim text above the field.
    pub(super) fn voice_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let interim = self.voice_interim.clone()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        Some(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .font_family(ty.ui_family)
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .child(icon(Icon::Mic, 14.0, c.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(interim),
                )
                .child(
                    Pill::compact("voice-stop", &t)
                        .label("Parar")
                        .tooltip("Esc")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_voice(cx))),
                )
                .into_any_element(),
        )
    }
}

/// The mic button of the composer controls.
pub(super) fn mic_button(
    composer: &Composer,
    recording: bool,
    cx: &mut Context<Composer>,
) -> AnyElement {
    let t = composer.theme;
    IconButton::new("cmp-mic", &t, Icon::Mic)
        .size(32.0)
        .active(recording)
        .emphasize_on_hover(true)
        .tooltip(if recording {
            "Detener dictado (Esc)"
        } else {
            "Dictado por voz"
        })
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_voice(window, cx)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[derive(Default)]
    struct FakeRecognizer {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        fail: bool,
    }

    struct Flags {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    impl Recognizer for FakeRecognizer {
        fn start(&mut self, _out: UnboundedSender<VoiceEvent>) -> Result<(), String> {
            if self.fail {
                return Err("sin micrófono".into());
            }
            self.started.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    fn fake(fail: bool) -> (Dictation<FakeRecognizer>, Flags) {
        let flags = Flags {
            started: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
        };
        let recognizer = FakeRecognizer {
            started: flags.started.clone(),
            stopped: flags.stopped.clone(),
            fail,
        };
        let (tx, _rx) = unbounded();
        (Dictation::new(recognizer, tx), flags)
    }

    #[test]
    fn start_records_and_stop_stops() {
        let (mut d, flags) = fake(false);
        assert_eq!(d.state(), VoiceState::Idle);
        assert_eq!(d.start(), VoiceEffect::default());
        assert!(flags.started.load(Ordering::SeqCst));
        assert!(d.is_recording());
        assert!(!d.stop());
        assert!(flags.stopped.load(Ordering::SeqCst));
        assert_eq!(d.state(), VoiceState::Idle);
    }

    #[test]
    fn start_failure_keeps_idle_and_explains() {
        let (mut d, _) = fake(true);
        let effect = d.start();
        assert!(!d.is_recording());
        assert!(effect.hint.unwrap().contains("sin micrófono"));
    }

    #[test]
    fn interim_is_kept_and_final_commits() {
        let (mut d, _) = fake(false);
        d.start();
        d.on_event(VoiceEvent::Interim("hola mu".into()));
        assert_eq!(d.interim(), Some("hola mu"));
        let effect = d.on_event(VoiceEvent::Final("hola mundo".into()));
        assert_eq!(effect.commit.as_deref(), Some("hola mundo"));
        assert_eq!(d.interim(), None);
    }

    #[test]
    fn blank_results_are_ignored() {
        let (mut d, _) = fake(false);
        d.start();
        assert_eq!(
            d.on_event(VoiceEvent::Final("   ".into())),
            VoiceEffect::default()
        );
        d.on_event(VoiceEvent::Interim("  ".into()));
        assert_eq!(d.interim(), None);
    }

    #[test]
    fn fallback_switches_to_win_h_and_stop_reports_it() {
        let (mut d, _) = fake(false);
        d.start();
        let effect = d.on_event(VoiceEvent::Fallback);
        assert_eq!(effect.hint.as_deref(), Some(FALLBACK_HINT));
        assert!(d.is_fallback());
        assert!(d.is_recording());
        // A `Stopped` after the fallback must not turn the button off behind the user's back.
        d.on_event(VoiceEvent::Stopped);
        assert!(d.is_recording());
        assert!(
            d.stop(),
            "the caller must toggle Win+H to stop Windows dictation"
        );
    }

    #[test]
    fn failed_event_stops_and_reports() {
        let (mut d, _) = fake(false);
        d.start();
        let effect = d.on_event(VoiceEvent::Failed("micrófono ocupado".into()));
        assert_eq!(effect.hint.as_deref(), Some("micrófono ocupado"));
        assert!(!d.is_recording());
    }
}
