<div align="center">

# FlyDive

**Control de escritorio de código abierto en Rust nativo para Linux, macOS y Windows.**
**Cualquier modelo. Un solo binario de ~10–14 MB. Pausa física inmediata y confirmación local.**

<sub>FlyDive es un fork independiente de <a href="https://github.com/lymvista/DeskDive">DeskDive</a>. Las imágenes y mediciones de abajo proceden de DeskDive.</sub>

<p>
  <a href="../../README.md">English</a> |
  <a href="../../README.zh-CN.md">简体中文</a> |
  <a href="README.ja.md">日本語</a> |
  <a href="README.ko.md">한국어</a> |
  Español |
  <a href="README.pt-BR.md">Português</a> |
  <a href="README.ru.md">Русский</a>
</p>

<p>
  <a href="../../LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-111214?style=flat-square"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platform-Linux%20|%20macOS%20|%20Windows-555555?style=flat-square">
  <a href="../../skills/flydive/SKILL.md"><img alt="Works with Claude Code, Codex, OpenCode, Cursor" src="https://img.shields.io/badge/works%20with-Claude%20Code%20|%20Codex%20|%20OpenCode%20|%20Cursor-111214?style=flat-square"></a>
</p>

<img alt="FlyDive operando Google Chrome y Excalidraw en vivo" src="../../assets/deskdive-demo.gif" width="880">

<sub>Captura real en X11 (Google Chrome + Excalidraw): HUD excluido de los fotogramas, bloqueo `Confirm action?` en acciones riesgosas, `Stop` en `10.74 ms` y `Cancel` en `15.89 ms`.</sub>

</div>

FlyDive ofrece a cualquier modelo de IA (o al agente de código que ya usas) observación rápida de pantalla, control de puntero y teclado, y superposiciones transparentes sin Electron ni requisito de CUDA. Mueve el ratón o pulsa una tecla para pausar al instante, y bloquea clics riesgosos tras un botón local `Confirm` que ninguna herramienta externa puede omitir.

---

## Instalación

### Instalar y conectar con tu agente de código

Pega esto en Claude Code, Codex, OpenCode o Cursor (o usa `npx skills add plantrungnampl/flydive`):

```text
Read https://raw.githubusercontent.com/plantrungnampl/flydive/main/skills/flydive/SKILL.md and set up FlyDive for me. Install the binary, run `flydive doctor --json`, and register it with `flydive connect <claude-code|codex|opencode|cursor|antigravity|github-copilot>` without changing existing providers or environment variables.
```

### Instalación directa

```sh
# Linux o macOS (las compilaciones Linux incluyen Wayland)
curl -fsSL https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.sh | sh

# Desde código fuente (Rust 1.89+; añade --features wayland en Linux)
cargo install --locked --git https://github.com/plantrungnampl/flydive
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/plantrungnampl/flydive/main/scripts/install.ps1 | iex
```

FlyDive aún no tiene binarios precompilados. Hasta que aparezcan en [GitHub Releases](https://github.com/plantrungnampl/flydive/releases), los scripts de instalación y los enlaces de descarga no funcionan: compila desde el código fuente. Después, verifica las descargas con `SHA256SUMS`.

<details>
<summary>Descargas directas y notas de primer inicio</summary>

| Plataforma | Archivo (`SHA256SUMS` junto al binario) | Target triple |
| --- | --- | --- |
| Windows x64 | [`flydive-x86_64-pc-windows-msvc.zip`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-pc-windows-msvc.zip) | `x86_64-pc-windows-msvc` |
| macOS Apple Silicon | [`flydive-aarch64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-apple-darwin.tar.gz) | `aarch64-apple-darwin` |
| macOS Intel | [`flydive-x86_64-apple-darwin.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-apple-darwin.tar.gz) | `x86_64-apple-darwin` |
| Linux x86_64 | [`flydive-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-x86_64-unknown-linux-gnu.tar.gz) | `x86_64-unknown-linux-gnu` |
| Linux ARM64 | [`flydive-aarch64-unknown-linux-gnu.tar.gz`](https://github.com/plantrungnampl/flydive/releases/latest/download/flydive-aarch64-unknown-linux-gnu.tar.gz) | `aarch64-unknown-linux-gnu` |

- **Windows**: Sin firma Authenticode aún; verifica [`SHA256SUMS`](https://github.com/plantrungnampl/flydive/releases/latest/download/SHA256SUMS) y pulsa **Más información -> Ejecutar de todas formas** si aparece SmartScreen.
- **macOS**: Quita cuarentena (`xattr -d com.apple.quarantine "$(command -v flydive)"`) y concede Grabación de pantalla, Accesibilidad y Monitoreo de entrada. Ver [docs/macos.md](../macos.md).
- **Linux X11 / Wayland**: Incluye `--features wayland` con base `GLIBC 2.39` (Ubuntu 24.04). En KDE Plasma ejecuta `flydive register` una vez. Ver [docs/wayland.md](../wayland.md).

</details>

---

## Elige tu entrada

| Caso de uso | Comando inicial | Qué incluye |
| --- | --- | --- |
| **Asistente independiente** | `flydive ui`<br>`flydive run --text-only` | Asistente inicial de 3 pasos, 8 idiomas de interfaz (incluye alemán y ruso), consola de terminal en 4 vistas (`Live`, `Models`, `Activity`, `System`), grabación local opcional y sesiones por voz o texto. |
| **Herramientas para agentes (MCP)** | `flydive connect claude-code`<br><sub>También: `codex`, `opencode`, `cursor`, `antigravity`, `github-copilot`</sub> | Registra `flydive mcp` de forma no destructiva (6 herramientas: `desktop_observe`, `desktop_act`, `overlay_annotate`, `session_status`, `session_resume`, `session_stop`). |
| **CLI con scripts y ACP local** | `flydive doctor --json`<br>`flydive uplink list` | 19 comandos con `--json` (incluye `record`) y enlaces ACP locales para `qwen`, `gemini`, `claude-agent-acp`, `codex-acp` y `qodercli`. |

Consulta [docs/cli-and-tui.md](../cli-and-tui.md) y [docs/configuration.md](../configuration.md).

---

## Arquitectura

![Arquitectura de cuatro capas de FlyDive v0.4](../../assets/deskdive-how-it-works.png)

Cuatro capas limpias: puntos de entrada (`ui`, `cli`, `mcp`, `uplink`, HUD nativo), demonio residente con control local y compuerta de seguridad, enrutador de inferencia de 5 roles (`Speech`, `Brain`, `Decide`, `Motor`, `Verify`, solo `Brain` es obligatorio) y 4 backends unificados (`X11`, `Wayland`, `macOS`, `Windows`). Detalles en [docs/architecture.md](../architecture.md) y en la [nota de arquitectura v0.4.0](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/es/).

---

## Seguridad y privacidad

- **Toma física de control**: Mover el ratón o pulsar una tecla pausa la automatización al instante y libera entradas activas.
- **Parada instantánea**: Doble `Escape` o botón `Stop` en el HUD.
- **Compuerta local `Confirm`**: Las acciones riesgosas esperan confirmación física local; MCP no puede aprobarlas. En backends Wayland sin verificación de origen físico, las tarjetas devuelven `Unavailable`.
- **Exclusión del HUD**: El panel flotante no aparece en las capturas propias.

---

## FlyDive vs OpenAI Skydive

![FlyDive v0.4 comparado con OpenAI Skydive](../../assets/deskdive-benchmarks.png)

| Dimensión | FlyDive | OpenAI Skydive |
| --- | --- | --- |
| **Licencia** | `MIT OR Apache-2.0` | Propietaria |
| **Modelos** | Cualquier modelo en 5 roles intercambiables | Solo modelos de OpenAI |
| **Plataformas** | Linux (X11 y Wayland), macOS, Windows | App de ChatGPT en macOS y Windows (sin Linux) |
| **Distribución y coste** | Binario único ~10–14 MB; $0 local o tus claves | ChatGPT Pro (`$100–$500/mes`) o Business Premium (`$125/mes`); promo de 1 h/sem en Plus y Business Standard hasta el 2 de enero de 2027 |
| **Interfaces** | TUI (8 idiomas), CLI de 19 comandos (`--json`), MCP, ACP local | UI de escritorio de consumo |

*Datos de comparación verificados el 20 de diciembre de 2026.*

---

## Verificado en 4 entornos de escritorio

| Entorno | Tamaño | Medición destacada | Límite actual |
| --- | --- | --- | --- |
| **Linux X11** | `13.8 MiB` | `5.74 ms` captura 1080p, `10.74 ms` Stop, `24.83 ms` Dexter | Workers GPU opcionales (solo CUDA) |
| **Linux Wayland** | `13.8 MiB` | KWin `ScreenShot2` `21.24 ms`, Sway escala `1.0 <-> 1.5` | Tarjetas Confirm/ACP rechazadas sin origen físico verificable |
| **macOS Apple Silicon** | `10.2 MiB` | `5.57–10.63 ms p50` liberación de control en Apple M4 | Quitar cuarentena y conceder permisos del sistema |
| **Windows 10/11** | `11.4 MiB` | HUD con capas, recuperación de bandeja, inicio TUI en `~872 ms` | Multim monitor con DPI mixto simultáneo pendiente |

Metodología completa y límites conocidos en [docs/benchmarks.md](../benchmarks.md).

---

## Documentación y comunidad

- **Guías**: [Arquitectura](../architecture.md) · [Configuración (`v1` y migración `v0.3`)](../configuration.md) · [CLI, TUI y ACP](../cli-and-tui.md) · [Benchmarks y límites](../benchmarks.md) · [macOS](../macos.md) · [Wayland y X11](../wayland.md)
- **Web e índice IA**: [Nota v0.4.0 (7 idiomas)](https://lymvista.github.io/DeskDive/notes/v0-4-architecture/es/) · [`llms.txt`](../../llms.txt) · [`SKILL.md`](../../skills/flydive/SKILL.md)
- **Comunidad**: [Discussions](https://github.com/plantrungnampl/flydive/discussions) · [CONTRIBUTING.md](../../CONTRIBUTING.md) · [GOVERNANCE.md](../../GOVERNANCE.md) · [CODE_OF_CONDUCT.md](../../CODE_OF_CONDUCT.md) · [ACCESSIBILITY.md](../../ACCESSIBILITY.md) · [SECURITY.md](../../SECURITY.md) · [Política de firma de código](../../SECURITY.md#code-signing-policy) · [NOTICE](../../NOTICE) · [`MIT`](../../LICENSE-MIT) OR [`Apache-2.0`](../../LICENSE-APACHE)
