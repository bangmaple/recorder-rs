use crate::settings::{Codec, Quality, Settings};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoder {
    Nvenc,
    Amf,
    Software,
}

pub fn quality_value(codec: Codec, q: Quality) -> u32 {
    let hevc = match q {
        Quality::Small => 32,
        Quality::Balanced => 28,
        Quality::High => 23,
    };
    match codec {
        Codec::Hevc => hevc,
        Codec::H264 => hevc - 3,
    }
}

pub fn encoder_name(codec: Codec, enc: Encoder) -> &'static str {
    match (codec, enc) {
        (Codec::Hevc, Encoder::Nvenc) => "hevc_nvenc",
        (Codec::H264, Encoder::Nvenc) => "h264_nvenc",
        (Codec::Hevc, Encoder::Amf) => "hevc_amf",
        (Codec::H264, Encoder::Amf) => "h264_amf",
        (Codec::Hevc, Encoder::Software) => "libx265",
        (Codec::H264, Encoder::Software) => "libx264",
    }
}

/// Per-encoder video codec tail shared by recording and editor export.
pub fn video_codec_args(codec: Codec, quality: Quality, enc: Encoder) -> Vec<String> {
    let qv = quality_value(codec, quality).to_string();
    let tail: &[&str] = match enc {
        Encoder::Nvenc => &["-rc", "vbr", "-cq", &qv, "-b:v", "0"],
        Encoder::Amf => &["-rc", "cqp", "-qp_i", &qv, "-qp_p", &qv],
        Encoder::Software => &["-crf", &qv, "-pix_fmt", "yuv420p"],
    };
    ["-c:v", encoder_name(codec, enc)]
        .iter()
        .chain(tail)
        .map(|x| x.to_string())
        .collect()
}

pub fn build_args(s: &Settings, enc: Encoder, with_audio: bool, out: &Path) -> Vec<String> {
    let video_in = format!("ddagrab=output_idx=0:framerate={}", s.fps);
    let out = out.to_string_lossy();
    let mut a = vec!["-y", "-f", "lavfi", "-i", video_in.as_str()];
    if with_audio {
        a.extend(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"]);
    }
    a.extend(["-map", "0:v"]);
    if with_audio {
        a.extend(["-map", "1:a"]);
    }
    // ddagrab yields D3D11 frames; the software encoder needs them in system memory.
    if enc == Encoder::Software {
        a.extend(["-vf", "hwdownload,format=bgra"]);
    }
    let codec_args = video_codec_args(s.codec, s.quality, enc);
    a.extend(codec_args.iter().map(String::as_str));
    // h264_nvenc emits B-frames by default; with an audio pipe attached that stalls the whole pipeline (4 s recording -> 0.8 s).
    a.extend(["-bf", "0"]);
    if with_audio {
        a.extend(["-c:a", "aac", "-b:a", "160k", "-shortest"]);
    }
    a.extend(["-frag_duration", "1000000", "-movflags", "+frag_keyframe+empty_moov+default_base_moof"]);
    a.push(&out);
    a.into_iter().map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parts must appear in this order; each part is a contiguous run of whole tokens.
    fn in_order(args: &[String], parts: &[&str]) -> bool {
        let hay = format!(" {} ", args.join(" "));
        let mut from = 0;
        for p in parts {
            match hay[from..].find(&format!(" {p} ")) {
                Some(i) => from += i + p.len() + 1,
                None => return false,
            }
        }
        true
    }

    #[test]
    fn quality_and_encoder_tables() {
        assert_eq!(quality_value(Codec::Hevc, Quality::Small), 32);
        assert_eq!(quality_value(Codec::Hevc, Quality::Balanced), 28);
        assert_eq!(quality_value(Codec::Hevc, Quality::High), 23);
        assert_eq!(quality_value(Codec::H264, Quality::Small), 29);
        assert_eq!(quality_value(Codec::H264, Quality::Balanced), 25);
        assert_eq!(quality_value(Codec::H264, Quality::High), 20);
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Nvenc), "hevc_nvenc");
        assert_eq!(encoder_name(Codec::H264, Encoder::Nvenc), "h264_nvenc");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Amf), "hevc_amf");
        assert_eq!(encoder_name(Codec::H264, Encoder::Amf), "h264_amf");
        assert_eq!(encoder_name(Codec::Hevc, Encoder::Software), "libx265");
        assert_eq!(encoder_name(Codec::H264, Encoder::Software), "libx264");
    }

    #[test]
    fn nvenc_hevc_balanced_60_with_audio() {
        let s = Settings::default();
        let a = build_args(&s, Encoder::Nvenc, true, Path::new("out.mp4"));
        assert_eq!(a[0], "-y");
        assert!(in_order(
            &a,
            &[
                "-f lavfi -i ddagrab=output_idx=0:framerate=60",
                "-f f32le -ar 48000 -ac 2 -i pipe:0",
                "-map 0:v -map 1:a",
                "-c:v hevc_nvenc -rc vbr -cq 28 -b:v 0",
                "-bf 0",
                "-c:a aac -b:a 160k",
                "-shortest",
                "-frag_duration 1000000 -movflags +frag_keyframe+empty_moov+default_base_moof",
                "out.mp4",
            ]
        ), "{a:?}");
        assert!(!a.iter().any(|x| x == "-vf" || x == "-pix_fmt"), "{a:?}");
    }

    #[test]
    fn software_h264_uses_hwdownload_and_crf() {
        let s = Settings { codec: Codec::H264, ..Settings::default() };
        let a = build_args(&s, Encoder::Software, true, Path::new("out.mp4"));
        assert!(in_order(&a, &["-vf hwdownload,format=bgra", "-c:v libx264", "-crf 25", "-pix_fmt yuv420p"]), "{a:?}");
    }

    #[test]
    fn amf_uses_qp() {
        let s = Settings::default();
        let a = build_args(&s, Encoder::Amf, true, Path::new("out.mp4"));
        assert!(in_order(&a, &["-c:v hevc_amf -rc cqp -qp_i 28 -qp_p 28"]), "{a:?}");
    }

    #[test]
    fn no_audio_has_no_pipe_and_no_shortest() {
        let s = Settings::default();
        let a = build_args(&s, Encoder::Nvenc, false, Path::new("out.mp4"));
        assert!(!a.iter().any(|x| x == "pipe:0" || x == "-shortest" || x == "-c:a" || x == "1:a"), "{a:?}");
        assert!(in_order(&a, &["-map 0:v", "-c:v hevc_nvenc", "out.mp4"]), "{a:?}");
    }
}
