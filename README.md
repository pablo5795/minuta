# Minuta

App de escritorio para Windows que graba reuniones (Teams, Zoom, Meet, lo que
sea), las transcribe en local con whisper.cpp y genera el acta y el resumen
con un modelo de lenguaje local (llama.cpp + Qwen3 4B). Nada sale del equipo.

## Estado: fase 3 + optimización (0.4)

- [x] Grabación de micrófono ("Yo") y audio del sistema ("Otros") en pistas separadas (WASAPI loopback)
- [x] Pausar, reanudar, descartar; notas rápidas durante la grabación
- [x] Descarga del modelo de Whisper en el primer arranque, con recomendación según la RAM
- [x] Transcripción local en español, en segundo plano y en cola
- [x] Filtro de silencios y de "alucinaciones" típicas de Whisper; eliminación del eco si no usas auriculares
- [x] Lista de reuniones con buscador (títulos, transcripciones y notas)
- [x] Transcripción editable, renombrar hablantes, reproductor sincronizado, "Mis notas"
- [x] Tema claro y oscuro según Windows
- [x] Acta con plantillas (secciones de texto, lista o tareas; elección automática por el título)
- [x] Resumen en prosa: breve, completo o detallado
- [x] Acta y resumen editables; casillas de tareas que se marcan
- [x] Reuniones largas: se resumen por partes y las partes se guardan en caché
- [x] Aviso cuando la transcripción cambia después de generar el acta
- [x] GPU con Vulkan (NVIDIA, AMD, Intel) para Whisper y para el modelo de IA, con vuelta a la CPU si falla
- [x] Whisper en una sola pasada por pista, sin silencios, y con el modelo cargado entre reuniones
- [x] Detección de reuniones (Teams, Zoom, Webex, Slack y navegador) con aviso al empezar y al terminar
- [x] Exportar a Markdown, Word y PDF (acta, resumen, transcripción y notas, a elegir)
- [x] Ajustes: micrófono y salida, apps vigiladas, atajo, modelos, carpeta, borrado de audio, tema
- [x] Segundo plano: icono en la bandeja, atajo global (Ctrl+Alt+R), inicio con Windows
- [x] Detección por sesiones de audio de Windows (micrófono o, sin micrófono, sonido de la llamada) y botón «Comprobar ahora»
- [x] Perfil del equipo (núcleos, RAM, GPU y VRAM, AVX2) y ajuste de Rendimiento: Automático, Máxima calidad, Más rápido
- [x] Modelos ligeros para equipos justos: Whisper base y Qwen3 1.7B (contexto de 8 192 tokens)
- [x] Transcripción durante la reunión por tramos (mitad de núcleos); al parar solo queda el final
- [x] Prioridad baja al procesar; llama-server con prioridad baja; Whisper se libera antes de la IA si falta memoria; IA precargada con GPU dedicada
- [x] Aviso claro en procesadores sin AVX2 (graba, pero no transcribe) en vez de cerrarse

## Estructura

```
ui/                 interfaz (HTML, CSS y JS sin dependencias)
src-tauri/src/
  audio.rs          captura, remuestreo a 16 kHz y WAV
  vad.rs            detección de voz por energía
  transcribe.rs     whisper.cpp + limpieza del texto
  models.rs         modelos de Whisper y de IA, ajustes y descarga
  perf.rs           perfil del equipo, modelos recomendados, hilos y prioridad
  templates.rs      plantillas del acta
  llm.rs            arranque y parada de llama-server
  docs.rs           prompts y generación del acta y del resumen
  detect.rs         detección de reuniones (sesiones de audio, registro y ventanas)
  background.rs     bandeja, atajo global, avisos, inicio con Windows
  export.rs         Markdown, Word y PDF (el PDF sin librerías, con Helvetica)
  storage.rs        reuniones en Documentos\Minuta\Reuniones
  lib.rs            comandos que llama la interfaz y cola de trabajos
```

El motor de IA es `llama-server.exe` (releases oficiales de llama.cpp) en la
carpeta `llama` junto a `Minuta.exe`. No se compila dentro de la app porque
whisper.cpp y llama.cpp incluyen cada uno su copia de ggml y chocarían al enlazar.

## Compilar

### Opción A: GitHub Actions (sin instalar nada)

1. Sube esta carpeta a un repositorio de GitHub (puede ser privado).
2. En la pestaña **Actions**, ejecuta **Compilar Minuta para Windows** (o haz push a `main`).
3. Al terminar (~15 min la primera vez), descarga el artefacto **Minuta-win64**: es el .zip portable,
   con `Minuta.exe`, `LEEME.txt` y la carpeta `llama`.

### Opción B: en tu PC con Windows

Necesitas, una sola vez:

```powershell
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive"
winget install Kitware.CMake
winget install LLVM.LLVM
```

Después, desde `src-tauri`:

Para la GPU instala también el SDK de Vulkan (https://vulkan.lunarg.com/sdk/home) y
compila con `--features "custom-protocol gpu"`.

```powershell
$env:GGML_NATIVE="OFF"; $env:GGML_AVX2="ON"; $env:GGML_FMA="ON"; $env:GGML_F16C="ON"
$env:CMAKE_MSVC_RUNTIME_LIBRARY="MultiThreaded"
$env:LIBCLANG_PATH="C:\Program Files\LLVM\bin"
cargo build --release --features "custom-protocol gpu"
```

El ejecutable queda en `src-tauri\target\release\minuta.exe`. Para el acta y el
resumen, crea a su lado una carpeta `llama` con el contenido de
`llama-<versión>-bin-win-vulkan-x64.zip` de https://github.com/ggml-org/llama.cpp/releases
(basta con `llama-server.exe` y las `.dll`).

Para probarla en modo desarrollo: `cargo run` (se abre con una consola donde ver los errores).

## Tests

```
cd src-tauri
cargo test
```
