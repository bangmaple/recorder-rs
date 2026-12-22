//! About page facts.

/// First line of `ffmpeg -version`; blank output counts as not found.
pub fn version_line(stdout: &str) -> String {
    stdout.lines().next().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(&crate::i18n::tr("ffmpeg not found")).to_string()
}

/// `ffmpeg -version`, first line. Blocking.
pub fn ffmpeg_version() -> String {
    let mut cmd = std::process::Command::new(crate::platform::tools::program("ffmpeg"));
    cmd.arg("-version");
    let out = crate::platform::process::no_window(&mut cmd).output();
    match out {
        Ok(o) if o.status.success() => version_line(&String::from_utf8_lossy(&o.stdout)),
        _ => crate::i18n::tr("ffmpeg not found").into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_takes_first_line_or_reports_missing() {
        assert_eq!(version_line("ffmpeg version 7.1 Copyright\nbuilt with gcc\n"), "ffmpeg version 7.1 Copyright");
        assert_eq!(version_line(""), "ffmpeg not found");
        assert_eq!(version_line("\n\nx"), "ffmpeg not found");
    }
}
