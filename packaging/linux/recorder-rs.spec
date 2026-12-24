# Local RPM spec for recorder-rs (L6.1). Expects a prebuilt binary in the rpm SOURCES dir as recorder-rs
# (copied there by the packager; cargo is not run inside rpmbuild), and beside it LICENSE and THIRD-PARTY-NOTICES.txt
# (packaging/notices.py --ffmpeg-dir none: this package uses the system's ffmpeg).
%global debug_package %{nil}
%global __os_install_post %{nil}

Name:           recorder-rs
Version:        0.1.0
Release:        1%{?dist}
Summary:        Screen, window, audio and webcam recorder
License:        LicenseRef-PolyForm-Strict-1.0.0
BuildArch:      x86_64
Requires:       ffmpeg
Requires:       xdg-desktop-portal
# pw-dump and pw-link: recording only the meeting app's audio (without them, all system sound)
Recommends:     pipewire-utils
# caption fonts: the rpm uses the host's copies (appimage.sh bundles the static ones)
Requires:       google-noto-sans-vf-fonts
Requires:       google-noto-sans-thai-vf-fonts
Requires:       google-noto-sans-cjk-fonts

%description
recorder-rs records the screen, a window, system and microphone audio and a webcam,
then edits and exports the result with ffmpeg.

%install
install -Dm0755 %{_sourcedir}/recorder-rs %{buildroot}%{_bindir}/recorder-rs
install -Dm0755 %{_sourcedir}/recorder-mcp %{buildroot}%{_bindir}/recorder-mcp
install -Dm0644 %{_sourcedir}/rs.recorder.Gpui.desktop %{buildroot}%{_datadir}/applications/rs.recorder.Gpui.desktop
install -Dm0644 %{_sourcedir}/recorder-rs.metainfo.xml %{buildroot}%{_metainfodir}/recorder-rs.metainfo.xml
install -Dm0644 %{_sourcedir}/recorder-rs.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/recorder-rs.svg
install -Dm0644 %{_sourcedir}/LICENSE %{buildroot}%{_datadir}/licenses/%{name}/LICENSE
install -Dm0644 %{_sourcedir}/THIRD-PARTY-NOTICES.txt %{buildroot}%{_datadir}/licenses/%{name}/THIRD-PARTY-NOTICES.txt

%files
%license %{_datadir}/licenses/%{name}/LICENSE
%license %{_datadir}/licenses/%{name}/THIRD-PARTY-NOTICES.txt
%{_bindir}/recorder-rs
%{_bindir}/recorder-mcp
%{_datadir}/applications/rs.recorder.Gpui.desktop
%{_metainfodir}/recorder-rs.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/recorder-rs.svg

%changelog
* Mon Dec 07 2026 recorder-rs packager <packager@localhost> - 0.1.0-1
- Initial local RPM: desktop entry, AppStream metadata, icon
