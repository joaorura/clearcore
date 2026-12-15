# ClearCore v0.1.0-beta.4 — escolha do modelo de IA: isolamento de voz v7 ou DeepFilterNet3 original

Agora você escolhe, no próprio app, qual modelo processa o microfone virtual: o **isolamento de voz v7** (o mesmo da beta.3, que mantém só a sua voz) ou o **DeepFilterNet3 original** (só redução de ruído, sem cadastro de voz). O ClearCore continua rodando inteiramente offline: sem nuvem, sem conta, nenhum áudio sai do computador.

---

## Novidades

- **Card "Modelo de IA"** na janela principal, com duas opções:
  - **Isolamento de voz v7** (padrão): remove o ruído e as outras vozes, mantendo só a sua. Usa o seu perfil de voz; modelo, proteção de voz e SHA-256 iguais aos da beta.3 (`b0f125d7…`).
  - **DeepFilterNet3 original**: só redução de ruído, sem isolamento de voz, com 30 ms de latência do modelo. **Não precisa de cadastro**: funciona logo depois de instalar.
- **Perfil de voz no modo DeepFilterNet3**: é opcional. Se você já tiver um, ele passa a definir **só o equalizador** (o timbre); a chave de isolamento some do card de perfil enquanto esse modelo estiver escolhido. Cadastrar ou recadastrar a voz continua funcionando e o perfil fica guardado para quando você voltar ao isolamento.
- **Troca sem reiniciar o microfone**: os dois modelos ficam carregados; o modelo novo aquece em paralelo enquanto o anterior continua tocando (até ~270 ms ao entrar no isolamento) e então entra com uma transição suave de 10 ms, sem estalo nem silêncio. A escolha fica salva (`noise_model` no `settings.json`) e vale nas próximas inicializações.
- **Mais estabilidade no Linux**: o helper do PipeWire passou a sincronizar o filtro entre a thread de áudio e a recarga do perfil, que antes podiam se cruzar.

## O que muda na prática

- **Tamanho**: os três grafos do DeepFilterNet3 (`models/stateful/`, 8,6 MB, com SHA-256 conferido no build e ao carregar) vão em duas cópias, como o pDFNet3 Pro (`models/` e `resources/models/`): ~17 MB a mais instalados.
- **Licença**: o DeepFilterNet3 é distribuído sob `MIT OR Apache-2.0` (Hendrik Schröter, projeto DeepFilterNet); a atribuição está em `models/stateful/NOTICE` e em `THIRD_PARTY_LICENSES`.
- **CPU**: o DeepFilterNet3 sozinho custa menos que o isolamento v7; com o isolamento escolhido, nada muda em relação à beta.3.

## Atenção ao atualizar

- Quem está na beta.3 recebe esta versão como atualização normal (`sudo dnf upgrade clearcore` no Fedora) e continua no isolamento de voz v7: a troca para o DeepFilterNet3 é opcional.

---

## 📦 Included Packages & Installers

| Platform / Distro | Architecture | Package Format | Direct Command / Installation |
| :--- | :--- | :--- | :--- |
| **Fedora / RHEL / openSUSE** | x86_64 / AArch64 | Native `.rpm` | `sudo dnf copr enable joaorura/clearcore && sudo dnf install -y clearcore` |
| **Debian / Ubuntu / Mint** | amd64 / arm64 | Native `.deb` | `curl -fsSL https://github.com/joaorura/clearcore/releases/download/v0.1.0-beta.4/Clearcore-0.1.0-beta.4_amd64.deb -o /tmp/clearcore.deb && sudo apt install -y /tmp/clearcore.deb` |
| **Linux (Universal)** | x86_64 / ARM64 | `.AppImage` / `.tar.gz` | `chmod +x Clearcore-*.AppImage && ./Clearcore-*.AppImage` |
| **Windows** | x64 | `.exe` (NSIS / Inno) & `.zip` | `winget install joaorura.Clearcore` (or run `Clearcore-Setup.exe`) |
| **Windows ARM64** | ARM64 (Snapdragon X) | `.zip` | Extract and run `Clearcore.exe` |
| **macOS** | Apple Silicon ARM64 | `.dmg` & `.tar.gz` | Open `Clearcore.dmg` or run `./install.sh` |

---

## 🔒 SHA-256 Integrity Verification

To ensure your downloaded binaries have not been corrupted or tampered with, verify the SHA-256 checksums before installation.

### Verification Commands

- **Linux**:
  ```bash
  sha256sum Clearcore-linux-x64.tar.gz
  ```

- **macOS**:
  ```bash
  shasum -a 256 Clearcore-darwin-arm64.tar.gz
  ```

- **Windows (PowerShell)**:
  ```powershell
  Get-FileHash -Algorithm SHA256 .\Clearcore-win32-x64.zip
  ```

---

## ⚡ Quick Start Guide

### Linux
1. Download and extract the archive:
   ```bash
   tar -xzf Clearcore-linux-x64.tar.gz
   cd Clearcore-linux-x64
   ```
2. Run directly or install to your user environment:
   ```bash
   # Run directly (standalone)
   ./clearcore

   # Or install system menu shortcut and autostart
   ./install.sh
   ```
3. Open your voice application (Discord, Zoom, OBS Studio) and select **"Realtime Noise Virtual Microphone"** (`realtime-noise-source`) as your input device.

### Windows
1. Download and extract **`Clearcore-win32-x64.zip`**.
2. Run **`Clearcore.exe`**:
   - The application automatically launches the companion background daemon (`realtime-noise-service.exe`) and minimizes to the system tray.
   - *SmartScreen*: In this open-source beta, Windows SmartScreen may show an "Unknown Publisher" prompt. Click **"More info"** -> **"Run anyway"**.
3. **Autostart on Boot**:
   ```powershell
   powershell .\resources\scripts\setup-autostart.ps1 -Action enable
   ```
4. **Virtual Microphone Driver (Kernel WaveRT)**:
   - Kernel drivers (`.sys`) in Windows require strict signing. For community beta testing:
     1. Open PowerShell or Command Prompt as **Administrator** and enable test signing:
        ```cmd
        bcdedit /set testsigning on
        ```
     2. Restart your computer.
     3. You can sign or check the driver with the bundled tools:
        ```powershell
        powershell .\resources\scripts\sign-windows-binaries.ps1
        powershell .\resources\scripts\check-virtual-mic-windows.ps1 -Recreate
        ```
   *(Note: The all-in-one `Clearcore-Setup.exe` with EV/WHQL signed driver pipeline is scheduled for General Availability).*

### macOS
1. Download and extract **`Clearcore-darwin-arm64.tar.gz`**.
2. Run the included `install.sh` with administrative privileges to place the CoreAudio HAL driver in `/Library/Audio/Plug-Ins/HAL/`:
   ```bash
   sudo ./install.sh
   ```
3. Launch **`Clearcore.app`** from your Applications folder.

---

## 💻 System Requirements

### Supported Operating Systems
- **Linux**: Ubuntu 22.04 LTS+, Fedora 38+, Arch Linux, Debian 12+, or any system with **PipeWire 0.3+** and **WirePlumber**.
- **Windows**: Windows 10 (build 19041+) or Windows 11 (22H2+) 64-bit.
- **macOS**: macOS 13 (Ventura), macOS 14 (Sonoma), or macOS 15 (Sequoia).

### Hardware Requirements
- **Processor**: 64-bit x86 processor with **AVX2** support (Intel Haswell / AMD Zen or newer), or Apple Silicon (M1/M2/M3/M4 via Rosetta 2 or native HAL).
- **RAM**: Minimum 512 MB free RAM (typical resident set size ~75 MB).
- **Disk Space**: ~250 MB free disk space.
- **CPU**: the pDFNet3 Pro runs on the CPU and requires x86-64 with AVX2. Known limitation of this beta: on ARM64 builds (Linux ARM64, Windows ARM64, macOS Apple Silicon) the isolation model does not load and the app reports `MODEL_LOAD_FAILED`. Hardware accelerators are not used by this release.

---

## 📋 Mudanças desta versão

### Adicionado
- Modo isolamento (pDFNet3 Pro v7): proteção de voz `neardet`, porte da proteção H8 do treino (só inferência). Enquanto o detector segura o alvo (p_alvo ≥ 0,35, 500 ms) o estágio ZERO é vetado; enquanto também há pista de voz próxima (fala e nível do hop a até 6 dB do pico com decaimento) o gate C não corta e cada bin mantém pelo menos −6 dB da entrada sem máscara. Ligada por padrão; `CLEARCORE_V7_VOICE_HOLD=0` desliga.
- Vetor de paridade `voice_hold_neardet`: todas as decisões por quadro idênticas à referência do treino e áudio acima de 100 dB de SNR em tract e ONNX Runtime.

### Alterado
- Vetores de paridade do v7 (`crates/model/tests/fixtures/pdfnet3_v7/`) regerados com falantes do VCTK 0.92 e do LibriSpeech dev-clean (CC BY 4.0, atribuição em `NOTICE.md`) no lugar do Common Voice.

### Mantido
- pDFNet3 Pro v3 full sem perfil, cadastro de voz guiado, cadeia DSP de estúdio, microfone virtual nativo (PipeWire, WaveRT, CoreAudio) e runtime OpenVINO embutido nos pacotes Linux x64 e Windows x64.

## 💬 Feedback & Bug Reports

As this is a Beta release, your feedback is crucial in helping us reach General Availability (GA):
- **Issue Tracker**: File bug reports and performance feedback on [GitHub Issues](https://github.com/joaorura/clearcore/issues).
- **Audio Diagnostics**: You can export diagnostic logs directly from the desktop application tray menu -> **Diagnostics**.
- **Security Vulnerabilities**: Please review [`SECURITY.md`](../SECURITY.md) for private reporting procedures.
