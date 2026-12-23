//! The voice of the Narrate step. The text only ever travels on stdin or through an API: never in a command line, a
//! script or a filter graph.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::fonts::{scripts_of, Script};
use super::Voice;
use crate::editor::cmd::{command, run_limited, Limits};
use crate::i18n::{tr, trf};

const TIMEOUT: Duration = Duration::from_secs(600);

/// The language `text` is spoken in: from its script or its Vietnamese letters, else `setting` (the transcript
/// language) when that is a Latin-script one, else English.
pub fn language_of(text: &str, setting: &str) -> String {
    for (_, script) in scripts_of(text, setting) {
        let code = match script {
            Script::Latin => continue,
            Script::Japanese => "ja",
            Script::Chinese => "zh",
            Script::Korean => "ko",
            Script::Thai => "th",
        };
        return code.into();
    }
    // đ ơ ư ă and the tone-marked block are Vietnamese among the languages offered
    if text.to_lowercase().chars().any(|c| matches!(c, 'đ' | 'ơ' | 'ư' | 'ă' | '\u{1ea0}'..='\u{1ef9}')) {
        return "vi".into();
    }
    match setting {
        "" | "auto" | "ja" | "zh" | "ko" | "th" => "en".into(),
        other => other.into(),
    }
}

/// The espeak-ng voice for `language`; none for Japanese (it cannot read kanji) and Thai (no tones).
pub fn espeak_voice(language: &str) -> Option<&str> {
    match language {
        "ja" | "th" => None,
        "zh" => Some("cmn"),
        other => Some(other),
    }
}

/// The first voice of `say -v '?'` (lines of `name  ll_CC  # sample`) that speaks `language`.
pub fn say_voice(list: &str, language: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let head = line.split('#').next()?.trim_end();
        let (name, locale) = head.rsplit_once(char::is_whitespace)?;
        (locale.split(['_', '-']).next() == Some(language)).then(|| name.trim().to_string())
    })
}

fn no_voice(language: &str) -> String {
    trf("No system voice for the language \"{0}\": install one, or use an external command", &[&language])
}

/// Runs `c` with `input` on stdin; a failure carries the end of its stderr.
fn run(c: Command, input: Option<&str>, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let lim = Limits { max_out: 1 << 20, max_err: 2000, kill: Some(cancel) };
    let (status, out, err) = run_limited(c, input.map(str::as_bytes), TIMEOUT, &tr("The voice took too long"), &lim)?;
    if status.success() {
        return Ok(out);
    }
    let err = String::from_utf8_lossy(&err);
    Err(trf("The voice failed ({0}): {1}", &[&status, &err.trim()]))
}

/// Writes `text`, spoken, to the WAV file `wav`.
pub fn speak(voice: Voice, program: &str, text: &str, language: &str, wav: &Path, cancel: &AtomicBool) -> Result<(), String> {
    match voice {
        Voice::Off => return Ok(()),
        Voice::System => system(text, language, wav, cancel)?,
        Voice::Command => {
            let program = program.trim();
            if program.is_empty() {
                return Err(tr("Enter the narration command in the workflow").into_owned());
            }
            let mut c = Command::new(program);
            crate::platform::process::no_window(&mut c);
            c.arg(wav);
            run(c, Some(text), cancel)?;
        }
    }
    if std::fs::metadata(wav).is_ok_and(|m| m.len() > 0) {
        Ok(())
    } else {
        Err(tr("The voice wrote no sound").into_owned())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn system(text: &str, language: &str, wav: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let voice = espeak_voice(language).ok_or_else(|| no_voice(language))?;
    let mut list = command("espeak-ng");
    list.arg(format!("--voices={voice}"));
    let list = run(list, None, cancel).map_err(|e| format!("{}: {e}", tr("Install espeak-ng to use the system voice")))?;
    // the first line is the table's header
    if String::from_utf8_lossy(&list).trim().lines().count() < 2 {
        return Err(no_voice(language));
    }
    let mut c = command("espeak-ng");
    c.args(["-v", voice, "--stdin", "-w"]).arg(wav);
    run(c, Some(text), cancel).map(drop)
}

#[cfg(target_os = "macos")]
fn system(text: &str, language: &str, wav: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut list = command("say");
    list.args(["-v", "?"]);
    let list = run(list, None, cancel)?;
    let voice = say_voice(&String::from_utf8_lossy(&list), language).ok_or_else(|| no_voice(language))?;
    let mut c = command("say");
    c.args(["-v", &voice, "--data-format=LEI16@22050", "-f", "-", "-o"]).arg(wav);
    run(c, Some(text), cancel).map(drop)
}

#[cfg(windows)]
fn system(text: &str, language: &str, wav: &Path, _cancel: &AtomicBool) -> Result<(), String> {
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::Storage::Streams::DataReader;

    let failed = |e: windows::core::Error| trf("The voice failed ({0}): {1}", &[&e.code(), &e.message()]);
    let speak = || -> windows::core::Result<Option<Vec<u8>>> {
        let mut chosen = None;
        for voice in SpeechSynthesizer::AllVoices()? {
            let tag = voice.Language()?.to_string();
            if tag.split('-').next() == Some(language) {
                chosen = Some(voice);
                break;
            }
        }
        let Some(voice) = chosen else { return Ok(None) };
        let synth = SpeechSynthesizer::new()?;
        synth.SetVoice(&voice)?;
        let stream = synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join()?;
        let size = u32::try_from(stream.Size()?).unwrap_or(u32::MAX);
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        let read = reader.LoadAsync(size)?.join()?;
        let mut bytes = vec![0; read as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(Some(bytes))
    };
    let bytes = speak().map_err(failed)?.ok_or_else(|| no_voice(language))?;
    std::fs::write(wav, bytes).map_err(|e| trf("cannot create {0}: {1}", &[&wav.display(), &e]))
}

/// Encodes the narration on its own, so the mux copies every stream and the recorded audio is never re-encoded.
pub fn to_aac(wav: &Path, out: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut c = command("ffmpeg");
    c.args(["-v", "error", "-n", "-i"]).arg(wav).args(["-c:a", "aac", "-b:a", "96k"]).arg(out);
    run(c, None, cancel).map(drop)
}

/// The recording's streams as they are, with the narration as the first audio track and the default (players play it); the recorded audio follows, not default. Nothing is mixed.
pub fn mux_args(source: &Path, narration: &Path, part: &Path) -> Vec<String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut args: Vec<String> = ["-n", "-hide_banner", "-i"].map(String::from).into();
    args.extend([path(source), "-i".into(), path(narration)]);
    args.extend(
        ["-map", "0:v?", "-map", "1:a", "-map", "0:a?", "-map", "0:s?", "-c", "copy", "-disposition:a", "0", "-disposition:a:0", "default", "-movflags", "+faststart"]
            .map(String::from),
    );
    args.push(path(part));
    args
}
