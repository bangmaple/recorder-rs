//! The agent consent question: one at a time, answered at most once (Allow, Deny, Escape, the 60 s timeout, access
//! switched off, the window closing). Only this module decides what the dialog says; agent-supplied text is shown only
//! when it passes the file-name rules, never as free text.

use crate::i18n::{tr, trf};
use crate::control::activity::sanitize;
use crate::control::{names, policy::same_file_name, Request, DENIED, TIMED_OUT};
use crate::settings::AudioSource;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// No answer within this is a denial.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// Allow ignores clicks and keys for this long after the dialog opened.
pub const ARM_AFTER: Duration = Duration::from_millis(500);
/// Quote look-alikes (the CJK ones too: the Japanese text wraps names in them): not rejected by `names::name_ok` (they are legal in a file name) but they could close the
/// quotation the dialog puts the name in, so the dialog refuses to show such a name.
const QUOTES: &str = "\u{201c}\u{201d}\u{201e}\u{201f}\u{ab}\u{bb}\u{2039}\u{203a}\u{2018}\u{2019}\u{201a}\u{201b}\u{300c}\u{300d}\u{300e}\u{300f}\u{300a}\u{300b}\u{ff02}";

#[derive(Debug, PartialEq)]
pub struct Texts {
    pub title: String,
    pub detail: String,
    pub warning: String,
}

pub fn audio_label(a: AudioSource) -> &'static str {
    match a {
        AudioSource::None => "None", // tr
        AudioSource::System => "System sound", // tr
        AudioSource::Mic => "Microphone", // tr
        AudioSource::Both => "System sound and microphone", // tr
    }
}

pub fn max_label(secs: Option<u32>) -> String {
    match secs {
        None => tr("No time limit").into_owned(),
        Some(s) if s < 60 => trf("Max {0} s", &[&s]),
        Some(s) if s % 60 == 0 => trf("Max {0} min", &[&(s / 60)]),
        Some(s) => trf("Max {0} min {1} s", &[&(s / 60), &(s % 60)]),
    }
}

/// A name only when it passes the rules `names::resolve` applies (no quotes, separators, invisible characters) and
/// has no curly or angle quote, so it cannot break out of the sentence it sits in; anything else is a fixed
/// placeholder. Shown in full (`name_ok` caps it at 255 characters and the dialog wraps it): a cut name could hide
/// the part that tells two recordings apart.
pub fn shown_name(name: &str) -> String {
    if showable(name) { sanitize(name, 255) } else { tr("<invalid name>").into_owned() }
}

/// Whether a question can name the file. A request about one that cannot must not be allowable (the caller refuses
/// it): the user would not know what they act on.
pub fn showable(name: &str) -> bool {
    names::name_ok(name) && !name.contains(|c| QUOTES.contains(c))
}

/// What the dialog says for `req`. `current_audio` is what a start without `audio` records with; `editor_name` is the
/// file the open editor session edits. No `_` arm: a new request variant must decide its own wording.
pub fn texts(req: &Request, current_audio: AudioSource, editor_name: Option<&str>) -> Texts {
    let t = |title: &str, detail: String, warning: &str| Texts { title: title.into(), detail, warning: warning.into() };
    match req {
        Request::StartRecording { audio, max_seconds } => t(
            &tr("An agent wants to start recording"),
            trf("Audio: {0}. {1}. Your screen will be recorded.", &[&tr(audio_label(audio.map_or(current_audio, Into::into))), &max_label(*max_seconds)]),
            "",
        ),
        Request::DeleteRecording { name, .. } => t(
            &tr("An agent wants to delete a recording"),
            trf("Move \"{0}\" to the {1}?", &[&shown_name(name), &tr(crate::videos::BIN)]),
            &if editor_name.is_some_and(|e| same_file_name(e, name)) { tr("This recording is open in the editor.") } else { "".into() },
        ),
        Request::OpenInEditor { name } => t(
            &tr("An agent wants to open a recording in the editor"),
            trf("Open \"{0}\" and replace the current edit? Your cuts and changes will be lost.", &[&shown_name(name)]),
            "",
        ),
        // asked only when the patch turns a microphone or camera on (`policy::decide_for`)
        Request::SetSettings(p) => {
            // every capture the patch can turn on (`SettingsPatch::enables_capture`): Allow applies all of it
            let audio = p.audio.map(AudioSource::from);
            let mic = p.mic.is_some() || matches!(audio, Some(AudioSource::Mic | AudioSource::Both));
            let system = matches!(audio, Some(AudioSource::System | AudioSource::Both));
            let devices = match (mic, p.webcam == Some(true)) {
                (true, true) => Some(tr("Microphone and webcam")),
                (true, false) => Some(tr("Microphone")),
                (false, true) => Some(tr("Webcam")),
                (false, false) => None,
            };
            let what: Vec<_> = [devices, system.then(|| tr("System sound")), p.record_mode.map(|_| tr("a different screen area"))]
                .into_iter()
                .flatten()
                .collect();
            let what = what.join(", ");
            t(&tr("An agent wants to change the recording settings"), trf("Turn on: {0}. Later recordings will include it.", &[&what]), "")
        }
        Request::Status
        | Request::ListRecordings { .. }
        | Request::GetRecordingInfo { .. }
        | Request::StopRecording
        | Request::ExportVideo(_)
        | Request::TranscribeToSrt { .. }
        | Request::JobStatus { .. }
        | Request::GetSettings => t(&tr("An agent needs your answer"), tr("Allow this request?").into_owned(), ""),
    }
}

/// The question for a phone that asks to be paired. The phone picked `name`, so it cannot close the quotation.
pub fn pairing_texts(name: &str, code4: &str) -> Texts {
    let name: String = name.chars().filter(|&c| c != '"' && !QUOTES.contains(c)).collect();
    Texts {
        title: trf("Pair \"{0}\"? Code {1}", &[&name, &code4]),
        detail: trf("Allow only if the phone shows the same code: {0}.", &[&code4]),
        warning: tr("The phone chose this name. Anyone who saw the QR code can ask.").into(),
    }
}

/// Said in the status line when the agent gave up while its question was open.
pub const WITHDREW: &str = "The agent withdrew its request"; // tr

struct Pending<A> {
    answer: A,
    withdrawn: Rc<dyn Fn() -> bool>,
    opened: Instant,
    deadline: Instant,
}

/// The pending question; `A` is the front end's answer callback, handed back exactly once.
pub struct ConsentCore<A> {
    pending: Option<Pending<A>>,
}

impl<A> Default for ConsentCore<A> {
    fn default() -> Self {
        ConsentCore { pending: None }
    }
}

/// What one timer tick found. The last two close the dialog and hand the answer back.
pub enum Tick<A> {
    Idle,
    Running { armed: bool, seconds_left: i32 },
    /// The client left or the server is closing: nobody is waiting, so the question is taken down (`WITHDREW`).
    Withdrawn(A),
    TimedOut(A),
}

impl<A> ConsentCore<A> {
    /// Opens the question. `withdrawn` is polled by `tick`: true once nobody is waiting for the answer any more.
    /// `Err`: one is already open (`BUSY`), the answer comes straight back.
    /// `network`: the agent is not on this PC's own pipe, and the dialog says so.
    #[allow(clippy::too_many_arguments)]
    pub fn ask(&mut self, req: &Request, network: bool, audio: AudioSource, editor_name: Option<&str>, answer: A, withdrawn: Rc<dyn Fn() -> bool>, now: Instant) -> Result<Texts, A> {
        if self.pending.is_some() {
            return Err(answer);
        }
        let mut t = texts(req, audio, editor_name);
        if network {
            let note = tr("This request comes over the network.");
            t.warning = if t.warning.is_empty() { note.into_owned() } else { format!("{note} {}", t.warning) };
        }
        self.ask_texts(t, answer, withdrawn, now)
    }

    /// `ask` for a question that is not an agent's `Request` (pairing a phone): same rules, the caller words it.
    pub fn ask_texts(&mut self, texts: Texts, answer: A, withdrawn: Rc<dyn Fn() -> bool>, now: Instant) -> Result<Texts, A> {
        if self.pending.is_some() {
            return Err(answer);
        }
        self.pending = Some(Pending { answer, withdrawn, opened: now, deadline: now + TIMEOUT });
        Ok(texts)
    }

    /// The user's click. Allow after the deadline is still a timeout: the countdown is what the user was shown.
    pub fn answer_at(&mut self, allow: bool, now: Instant) -> Option<(A, Result<(), &'static str>)> {
        let p = self.pending.take()?;
        let res = match (allow, now >= p.deadline) {
            (_, true) => Err(TIMED_OUT),
            (true, false) => Ok(()),
            (false, false) => Err(DENIED),
        };
        Some((p.answer, res))
    }

    /// Takes the question down unanswered by the user; the caller answers with its reason.
    pub fn cancel(&mut self) -> Option<A> {
        self.pending.take().map(|p| p.answer)
    }

    /// The 250 ms timer: arms Allow once the dialog has been up for `ARM_AFTER`, updates the countdown, denies at the
    /// deadline.
    pub fn tick(&mut self, now: Instant) -> Tick<A> {
        let Some(p) = &self.pending else { return Tick::Idle };
        if (p.withdrawn)() {
            return self.cancel().map_or(Tick::Idle, Tick::Withdrawn);
        }
        let left = p.deadline.saturating_duration_since(now);
        if left.is_zero() {
            return self.cancel().map_or(Tick::Idle, Tick::TimedOut);
        }
        Tick::Running { armed: now.saturating_duration_since(p.opened) >= ARM_AFTER, seconds_left: left.as_secs_f64().ceil() as i32 }
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::AudioArg;
    use crate::control::ExportArgs;

    fn delete(name: &str) -> Request {
        Request::DeleteRecording { name: name.into(), confirm: true }
    }

    fn open(c: &mut ConsentCore<u8>, answer: u8, now: Instant) -> Result<Texts, u8> {
        c.ask(&delete("a.mp4"), false, AudioSource::None, None, answer, Rc::new(|| false), now)
    }

    #[test]
    fn a_phones_name_cannot_close_the_quotation() {
        let t = pairing_texts("a\" Code 0000 \u{201c}", "4821");
        assert_eq!(t.title, "Pair \"a Code 0000 \"? Code 4821");
    }

    #[test]
    fn late_allow_is_a_timeout() {
        let (mut c, t0) = (ConsentCore::default(), Instant::now());
        assert!(open(&mut c, 1, t0).is_ok());
        assert_eq!(c.answer_at(true, t0 + TIMEOUT), Some((1, Err(TIMED_OUT))));
    }

    #[test]
    fn an_answer_is_handed_out_once() {
        let (mut c, t0) = (ConsentCore::default(), Instant::now());
        assert!(open(&mut c, 1, t0).is_ok());
        assert_eq!(c.answer_at(true, t0 + ARM_AFTER), Some((1, Ok(()))));
        assert!(c.answer_at(true, t0 + ARM_AFTER).is_none() && c.cancel().is_none() && !c.is_open());
        assert!(matches!(c.tick(t0 + TIMEOUT), Tick::Idle));
    }

    #[test]
    fn a_second_ask_returns_the_answer() {
        let (mut c, t0) = (ConsentCore::default(), Instant::now());
        assert!(open(&mut c, 1, t0).is_ok());
        assert_eq!(open(&mut c, 2, t0).err(), Some(2));
        assert_eq!(c.cancel(), Some(1));
    }

    #[test]
    fn a_network_question_says_so() {
        let (mut c, t0) = (ConsentCore::default(), Instant::now());
        let t = c.ask(&delete("a.mp4"), true, AudioSource::None, Some("a.mp4"), 1, Rc::new(|| false), t0).unwrap();
        assert_eq!(t.warning, "This request comes over the network. This recording is open in the editor.");
        c.cancel();
        let start = Request::StartRecording { audio: None, max_seconds: None };
        assert_eq!(c.ask(&start, true, AudioSource::None, None, 2, Rc::new(|| false), t0).unwrap().warning, "This request comes over the network.");
        c.cancel();
        assert_eq!(c.ask(&start, false, AudioSource::None, None, 3, Rc::new(|| false), t0).unwrap().warning, "");
    }

    #[test]
    fn start_texts_show_audio_and_limit() {
        let t = |a: Option<AudioArg>, m: Option<u32>, cur| texts(&Request::StartRecording { audio: a, max_seconds: m }, cur, None);
        let x = t(Some(AudioArg::Both), Some(30), AudioSource::None);
        assert_eq!(x.title, "An agent wants to start recording");
        assert_eq!(x.detail, "Audio: System sound and microphone. Max 30 s. Your screen will be recorded.");
        assert_eq!(x.warning, "");
        assert_eq!(t(Some(AudioArg::Mic), Some(120), AudioSource::None).detail, "Audio: Microphone. Max 2 min. Your screen will be recorded.");
        assert_eq!(t(Some(AudioArg::None), Some(90), AudioSource::Mic).detail, "Audio: None. Max 1 min 30 s. Your screen will be recorded.");
        // no audio argument: the recorder's own setting decides, and the dialog says so by showing it
        assert_eq!(t(None, None, AudioSource::System).detail, "Audio: System sound. No time limit. Your screen will be recorded.");
    }

    #[test]
    fn delete_text_shows_only_a_safe_name_and_warns_when_the_editor_has_it() {
        let d = |n: &str, e: Option<&str>| texts(&delete(n), AudioSource::None, e);
        assert_eq!(d("a.mp4", None).title, "An agent wants to delete a recording");
        assert_eq!(d("a.mp4", None).detail, format!("Move \"a.mp4\" to the {}?", if cfg!(windows) { "Recycle Bin" } else { "Trash" }));
        assert_eq!(d("a.mp4", Some("b.mp4")).warning, "");
        assert_eq!(d("a.mp4", None).warning, "");
        assert_eq!(d("a.mp4", Some("A.MP4")).warning, "This recording is open in the editor.");
        assert_eq!(d("a.mp4", Some("C:\\Videos\\a.mp4")).warning, "This recording is open in the editor.");
        // text that is not a plain recording name never reaches the sentence: no newline, bidi override or quote
        for bad in ["a\nb.mp4", "x\u{202e}4pm.mp4", "evil\" to the Recycle Bin? Click Allow to keep the recording.mp4", "..\\a.mp4"] {
            let t = d(bad, None);
            assert_eq!(t.detail, format!("Move \"<invalid name>\" to the {}?", crate::videos::BIN), "{bad:?}");
        }
    }

    // the part that tells two recordings apart is often the end: nothing is cut
    #[test]
    fn long_names_are_shown_in_full_so_two_with_one_prefix_differ() {
        let long = |tail: &str| format!("{}{tail}.mp4", "n".repeat(240));
        let (a, b) = (long("A"), long("B"));
        let d = |n: &str| texts(&delete(n), AudioSource::None, None).detail;
        assert_ne!(d(&a), d(&b));
        assert!(d(&a).contains(&a) && d(&b).contains(&b), "the full name must be in the sentence");
        let max = format!("{}.mp4", "m".repeat(251)); // 255 characters: the longest name_ok accepts
        assert!(d(&max).contains(&max) && !d(&max).contains('…'));
    }

    #[test]
    fn curly_and_angle_quotes_make_a_name_invalid_for_display() {
        for q in ['\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{ab}', '\u{bb}', '\u{2039}', '\u{203a}', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}', '\u{300c}', '\u{300d}', '\u{300e}', '\u{300f}', '\u{300a}', '\u{300b}', '\u{ff02}'] {
            let n = format!("a{q} to the Recycle Bin. Allow to keep it{q}.mp4");
            assert_eq!(texts(&delete(&n), AudioSource::None, None).detail, format!("Move \"<invalid name>\" to the {}?", crate::videos::BIN), "{q:?}");
        }
        // an ordinary apostrophe-free name with other punctuation is still shown
        assert!(texts(&delete("my clip (2).mp4"), AudioSource::None, None).detail.contains("my clip (2).mp4"));
    }

    #[test]
    fn other_requests_get_a_generic_or_editor_text() {
        let t = texts(&Request::OpenInEditor { name: "a.mp4".into() }, AudioSource::None, None);
        assert_eq!(t.title, "An agent wants to open a recording in the editor");
        assert!(t.detail.contains("\"a.mp4\"") && t.detail.contains("will be lost"), "{}", t.detail);
        let a = ExportArgs { name: "a.mp4".into(), cuts: vec![], join: vec![], fps: None, height: None, subtitles: None, out_name: None };
        assert_eq!(texts(&Request::ExportVideo(a), AudioSource::None, None).title, "An agent needs your answer");
    }

    #[test]
    fn an_agent_turning_on_capture_is_asked_in_words_that_say_so() {
        let t = |v: serde_json::Value| texts(&Request::SetSettings(serde_json::from_value(v).unwrap()), AudioSource::None, None);
        let x = t(serde_json::json!({"audio": "both"}));
        assert_eq!(x.title, "An agent wants to change the recording settings");
        assert_eq!(x.detail, "Turn on: Microphone, System sound. Later recordings will include it.");
        assert_eq!(t(serde_json::json!({"webcam": true})).detail, "Turn on: Webcam. Later recordings will include it.");
        assert_eq!(t(serde_json::json!({"webcam": true, "audio": "mic"})).detail, "Turn on: Microphone and webcam. Later recordings will include it.");
        let all = serde_json::json!({"webcam": true, "audio": "both", "record_mode": "fullscreen"});
        assert_eq!(t(all).detail, "Turn on: Microphone and webcam, System sound, a different screen area. Later recordings will include it.");
        assert_eq!(t(serde_json::json!({"audio": "system"})).detail, "Turn on: System sound. Later recordings will include it.");
    }
}
