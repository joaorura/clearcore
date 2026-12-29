%global tag_version v0.1.0-beta.5

Name:           clearcore
Version:        0.1.0_beta.5
Release:        1%{?dist}
Summary:        Realtime AI Noise Suppression Virtual Microphone (DeepFilterNet3)
License:        PolyForm Noncommercial 1.0.0
URL:            https://github.com/joaorura/clearcore
Source0:        LICENSE
Source1:        clearcore.desktop
Source2:        clearcore.png

ExclusiveArch:  x86_64 aarch64
AutoReqProv:    no
BuildRequires:  curl, tar
Requires:       pipewire >= 0.3.0
# AutoReqProv is off (the bundle ships its own libs), so the runtime libraries
# needed by the Electron UI, the Rust daemon and the PipeWire helper are listed
# explicitly. Derived from the NEEDED entries of the packaged ELF files.
Requires:       alsa-lib
Requires:       at-spi2-atk
Requires:       at-spi2-core
Requires:       atk
Requires:       cairo
Requires:       cups-libs
Requires:       dbus-libs
Requires:       expat
Requires:       glib2
Requires:       gtk3
Requires:       libX11
Requires:       libXcomposite
Requires:       libXdamage
Requires:       libXext
Requires:       libXfixes
Requires:       libXrandr
Requires:       libgcc
Requires:       libstdc++
Requires:       libxcb
Requires:       libxkbcommon
Requires:       mesa-libgbm
Requires:       nspr
Requires:       nss
Requires:       nss-util
Requires:       pango
Requires:       pipewire-libs
Requires:       systemd-libs
# The x86_64 bundle embeds the OpenVINO runtime (CPU/GPU/NPU plugins, TBB) under
# /opt/clearcore/resources/openvino, taken from the pinned `openvino` wheel (see
# packaging/openvino/openvino-runtime.lock). Its libraries carry RPATH $ORIGIN and the daemon
# dlopens libopenvino_c by absolute path, so nothing goes to ld.so.conf and AutoReqProv stays
# off (the bundled .so files must not be provided to, or required from, the system). Their
# external needs are glibc/libstdc++/libgcc (already required) and, for the GPU plugin,
# libOpenCL.so.1. The NPU/GPU drivers are optional: without them OpenVINO uses the CPU or the
# daemon stays on tract.
%ifarch x86_64
Recommends:     OpenCL-ICD-Loader
Recommends:     intel-npu-driver
Recommends:     oneapi-level-zero
Recommends:     intel-level-zero
%endif

%description
Clearcore is a first-party realtime noise-suppression virtual microphone
powered by DeepFilterNet3 ONNX, PipeWire C bridge, and Rust supervisor daemon.
Provides voice isolation, neural EQ acoustic calibration, and studio DSP.

%prep
mkdir -p dist
%ifarch x86_64
curl -fsSL --retry 3 --retry-delay 5 -o bundle.tar.gz https://github.com/joaorura/clearcore/releases/download/%{tag_version}/Clearcore-linux-x64.tar.gz
%endif
%ifarch aarch64
curl -fsSL --retry 3 --retry-delay 5 -o bundle.tar.gz https://github.com/joaorura/clearcore/releases/download/%{tag_version}/Clearcore-linux-arm64.tar.gz
%endif
tar -xzf bundle.tar.gz -C dist --strip-components=1

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}/opt/clearcore
cp -a dist/* %{buildroot}/opt/clearcore/

mkdir -p %{buildroot}/usr/bin
cat << 'WRAPPER' > %{buildroot}/usr/bin/clearcore
#!/usr/bin/env bash
exec /opt/clearcore/clearcore "$@"
WRAPPER
chmod 0755 %{buildroot}/usr/bin/clearcore

mkdir -p %{buildroot}/usr/share/applications
cp %{SOURCE1} %{buildroot}/usr/share/applications/clearcore.desktop

mkdir -p %{buildroot}/usr/share/icons/hicolor/512x512/apps
cp %{SOURCE2} %{buildroot}/usr/share/icons/hicolor/512x512/apps/clearcore.png

%files
/opt/clearcore
/usr/bin/clearcore
/usr/share/applications/clearcore.desktop
%{_datadir}/icons/hicolor/512x512/apps/clearcore.png

%post
gtk-update-icon-cache -f -t /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database /usr/share/applications 2>/dev/null || true

%postun
gtk-update-icon-cache -f -t /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database /usr/share/applications 2>/dev/null || true

%changelog
* Tue Dec 29 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.5-1
- Beta 5: fix the TensorRT engine compile from the app: trtexec gets LD_LIBRARY_PATH,
  models and engines are found through the app's model paths (not the cwd), and a
  compile that produces nothing reports a clear error. Engines in the old
  ~/.local/share/clearcore/models/tensorrt are no longer detected; recompile them.
* Tue Dec 15 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.4-1
- Beta 4: choose the AI model in the app ("Modelo de IA"): voice isolation v7 (pDFNet3 Pro
  v7 with voice protection, unchanged from beta 3, the default) or the original
  DeepFilterNet3 (noise reduction only, no voice isolation, 30 ms of latency).
- The DeepFilterNet3 mode needs no voice enrollment; an existing voice profile only sets
  the equalizer there. The choice is saved in settings.json (noise_model).
- Switching models while the virtual microphone runs is seamless (both models stay
  loaded; the new one warms up while the old one is still heard, then a 10 ms
  cross-fade; no silence, no restart).
- Ships models/stateful/ (DeepFilterNet3, MIT OR Apache-2.0, NOTICE included; 8.6 MB per copy,
  two copies like the pDFNet3 Pro, SHA-256 pinned).
* Wed Dec 02 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.3-1
- Beta 3: voice protection in isolation mode (pDFNet3 Pro v7, H8 neardet, on by default):
  while the detector recognises your voice, the silence gate does not cut and every band
  keeps at least -6 dB of the input. Audible cuts in your speech drop from 7.7 to 0.65 per
  minute; silence stays at 32 dB or more of attenuation.
- Trade-off: another voice is attenuated only ~4.5 dB instead of 11-12 dB.
- CPU of the isolation mode: tract 73 -> 102 ms/s, ONNX Runtime 42 -> 56 ms/s.
- CLEARCORE_V7_VOICE_HOLD=0 turns the protection off (diagnostics).
- Isolation model unchanged: pDFNet3 Pro v7, same as beta 2.
* Sun Nov 15 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.2-1
- Beta 2: the virtual microphone resets the model state when it resumes from the idle
  pause, so audio from before the pause is no longer replayed.
- Level meters (pavucontrol and other monitor/passive links) no longer keep the model
  running.
- CI runs on GitHub-hosted runners; releases are published to WinGet automatically.
- Isolation model unchanged: pDFNet3 Pro v7, same as beta 1.

* Sun Nov 15 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.1-1
- Republished beta 1 with the pDFNet3 Pro v7 (A2-300k, silence gate C) as the voice
  isolation model when a voice profile is applied (240 ms total latency with a profile);
  the Pro v3 full keeps running without a profile. The v7 archive is SHA-256 pinned.
- Voice profiles from earlier builds must be enrolled again.

* Tue Nov 10 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.1-1
- Republished beta 1: pDFNet3 Pro v3 full (speaker embedding conditioning) is the only
  isolation model, with the enrollment v3 model (both SHA-256 pinned); the voice profile is
  off by default and is turned on when a new profile is generated.
- Source is clean under cargo clippy -D warnings and cargo fmt --check.

* Mon Nov 09 2026 João Rura <joaorura@users.noreply.github.com> - 0.1.0_beta.1-1
- First beta release: pDFNet3 Pro (FiLM voice-profile conditioning) bundled as the only
  isolation model and loaded by default (SHA-256 pinned, no fallback model), voice enrollment
  and profile, PipeWire virtual microphone, studio DSP chain and desktop app.
