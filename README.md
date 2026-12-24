# FreePlay Desktop

Cliente de escritorio nativo, ligero y multiplataforma (Linux y Windows) para escuchar música de YouTube, escrito en Rust puro con `eframe` / `egui`. Reproduce en streaming o sin conexión, mantiene una biblioteca local en SQLite, muestra letras sincronizadas y ofrece un ecualizador y un visualizador de audio en tiempo real, con una interfaz de paneles flotantes, controles con relieve y cinco temas de color.

La reproducción corre a cargo de `mpv` y la extracción de audio de `yt-dlp`. No hace falta iniciar sesión ni tener API keys de Google.

## Características principales

- **Vista principal e inmersiva:** inicio con tus playlists, biblioteca, cola de reproducción y barra inferior con portada, controles y progreso; además de un modo inmersivo en dos columnas con la portada en grande sobre un degradado ambiental tomado de sus colores y letras en estilo karaoke a la derecha.

- **Temas:** Oscuro, Minimalista oscuro, Minimalista claro, Claro y Grises, con vista previa en Configuración → Apariencia. El cambio es inmediato y se recuerda entre sesiones. Todos cumplen el contraste WCAG AA en textos y controles.
- **Sin cuentas ni claves:** búsqueda y reproducción mediante `yt-dlp`, sin inicio de sesión ni API keys de Google.
- **Búsqueda flexible:** busca en YouTube, filtra tu biblioteca local o pega enlaces directos de videos y playlists (`youtube.com`, `youtu.be`, `music.youtube.com`).
- **Radio automática sin duplicados:** al reproducir un resultado de búsqueda, la cola se llena sola con el mix de YouTube (`RD{id}`). Las versiones repetidas (en vivo, remix, lyric video, etc.) se descartan comparando títulos con similitud Jaro-Winkler / Levenshtein.
- **Biblioteca y playlists en SQLite:** canciones, playlists y letras se guardan en una base local (`musica.db`). La sesión (cola, posición, volumen, ecualizador) se restaura al abrir la app.
- **Modo offline:** descarga playlists completas en segundo plano. Las pistas descargadas se reproducen desde el disco sin conexión.
- **Portadas:** las miniaturas de YouTube se descargan, se recortan en cuadrado y se guardan en caché local para verlas también sin conexión. Puedes asignar portadas propias (`.jpg`, `.png`, `.webp`) a canciones y playlists con el selector de archivos del sistema. La portada personalizada siempre tiene prioridad.
- **Letras sincronizadas:** letras LRC de [LRCLIB](https://lrclib.net) con respaldo en los subtítulos de YouTube. El verso activo se resalta palabra por palabra, se puede ajustar el desfase (±0.5 s) y un clic en un verso salta a ese momento. Las letras verificadas se guardan para usarlas sin conexión.
- **Ecualizador en tiempo real:** 5 bandas (`60 Hz`, `230 Hz`, `910 Hz`, `3.6 kHz`, `14 kHz`, de `-12 dB` a `+12 dB`) aplicadas al vuelo con el filtro `lavfi` de `mpv`. Incluye controles simplificados de graves, medios y agudos, y los presets `Plano`, `Bass Boost`, `Vocal` y `Agudos`.
- **Volumen parejo (opcional):** iguala la sonoridad de las canciones a -14 LUFS con el filtro `loudnorm` de `mpv`, para que no haya saltos de volumen entre videos. Se activa en Configuración → Sonido.
- **Fundido cruzado y reproducción sin pausas (opcionales):** mezcla el final de una canción con el principio de la siguiente (de 1 a 8 s) o las une sin silencio, para conciertos y álbumes continuos. El fundido usa un segundo proceso de `mpv`, que solo se arranca si está activado. Ambos funcionan con canciones descargadas y por streaming.
- **Salida de audio:** elige por dónde suena FreePlay (bocinas, audífonos, Bluetooth) desde el icono de audífonos de la barra inferior o en Configuración → Sonido, sin cambiar la salida del sistema. Si se desconecta, la música sigue por la predeterminada y vuelve a la elegida al reconectarla.
- **Diagnóstico y actualización de yt-dlp:** Configuración → Diagnóstico muestra las versiones de `mpv`, `yt-dlp` y `ffmpeg`, prueba los servicios y lista los errores recientes con un consejo para cada uno. Si hay un `yt-dlp` más nuevo, lo descarga de su página oficial, verifica su SHA-256 y lo usa solo en FreePlay; el del sistema no se modifica.
- **Ahorro en segundo plano:** mientras usas otra ventana (un juego, por ejemplo), FreePlay detiene el visualizador, la captura de audio y las animaciones sin tocar la música. Se desactiva en Configuración → Escritorio, por si quieres ver el visualizador en otra pantalla.
- **Registro de fallos:** los arranques, cierres y errores graves se anotan en `registro.log`, junto a la base de datos (`~/.local/share/freeplay/` en Linux). Un inicio sin su cierre indica que la app o el equipo se detuvieron de golpe.
- **Visualizador FFT a 60 FPS:** barras simétricas y círculo de onda dibujados con `egui::Painter`. En Linux analiza el audio real del sistema con `parec` + `rustfft`; si `parec` no está disponible, muestra una animación aproximada basada en la actividad del reproductor. El modo de color «Portada» (por defecto) pinta barras, onda, fondo y karaoke con la paleta dominante de la carátula que suena.
- **Acentos según la portada:** la barra del reproductor, la barra de progreso y los botones activos se tiñen con los colores de la canción actual, con transiciones suaves. Se desactiva en Configuración → Apariencia.
- **Mini-reproductor flotante:** la ventana se convierte en una barra compacta o un cuadrado con la carátula, sin bordes y siempre encima, acoplado a la esquina elegida. Los controles y el tiempo aparecen al pasar el ratón; la barra de progreso inferior permite saltar con un clic. Se arrastra para moverlo, clic derecho cambia forma y esquina, y doble clic vuelve a la ventana completa. En Wayland el compositor decide la posición y si queda por encima.
- **Paleta de comandos (`Ctrl+K`):** buscador rápido para saltar a cualquier canción de la biblioteca, playlist, preset de ecualizador, vista (inicio, biblioteca, cola, visualizador, modo inmersivo) o acción, todo desde el teclado.
- **Controles de reproducción:** aleatorio, repetir (cola o una canción), cola de usuario, precarga de la siguiente pista y menú contextual por canción (agregar a la cola, guardar en playlist, cambiar portada, quitar de la playlist).
- **Controles multimedia del sistema:** integración con MPRIS2 en Linux y SMTC en Windows. Las teclas multimedia del teclado, el panel del sistema y la pantalla de bloqueo controlan la reproducción (play/pausa, siguiente, anterior, saltos y volumen) y muestran título, artista y portada de la canción actual.
- **Bandeja del sistema y notificaciones:** al cerrar la ventana la música sigue sonando y FreePlay queda en la bandeja, con un menú para mostrar la ventana, pausar, cambiar de canción o salir. Al cambiar de canción con la ventana en segundo plano aparece una notificación con título, artista y portada. Ambas opciones se pueden desactivar en Configuración → Escritorio. En GNOME, la bandeja requiere la extensión AppIndicator; sin bandeja, cerrar la ventana cierra la app. En Wayland la ventana se minimiza en lugar de ocultarse, porque el compositor no permite ocultarla.
- **Control de memoria (opcional):** en Configuración → Memoria se puede activar un monitor que muestra en la barra lateral la RAM que usan la app y `mpv`, con un botón para liberar las portadas que no están en pantalla y otros datos temporales sin detener la música. Viene desactivado.

### Atajos

Los atajos de teclado se pueden cambiar o quitar en Configuración → Atajos de teclado. Con un campo de texto enfocado solo responden los que usan `Ctrl` o `Alt`.

| Acción | Atajo por defecto |
| --- | --- |
| Paleta de comandos | `Ctrl+K` |
| Reproducir / pausar | `Espacio` |
| Siguiente / anterior | `Ctrl+→` / `Ctrl+←` |
| Adelantar / retroceder 10 s | `→` / `←` |
| Subir / bajar volumen | `Ctrl+↑` / `Ctrl+↓` |
| Silenciar · Aleatorio · Repetir | `M` · `S` · `R` |
| Mini-reproductor flotante | `Ctrl+M` |
| Modo inmersivo · Visualizador | `L` · `V` |
| Ir al buscador · Configuración | `Ctrl+F` · `Ctrl+,` |
| Buscar | `Enter` en la barra de búsqueda |
| Menú de una canción | Clic derecho sobre la fila |
| Abrir la vista inmersiva | Clic en la portada o el título de la barra inferior |

## Requisitos del sistema

### Tiempo de ejecución

| Herramienta | Uso | Obligatorio |
| --- | --- | --- |
| [`mpv`](https://mpv.io) | Motor de reproducción y ecualizador | Sí |
| [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) | Búsqueda, streaming, descargas y subtítulos | Sí |
| `ffmpeg` | Extracción de audio en las descargas offline | Recomendado |
| `parec` / `pactl` (PulseAudio o PipeWire-Pulse) | Captura de audio para el visualizador (solo Linux) | Opcional |
| `xdg-desktop-portal` | Selector de archivos para portadas (solo Linux) | Recomendado |

En Windows, `mpv.exe` y `yt-dlp.exe` (y `ffmpeg.exe` si se usa) deben estar en el `PATH` o en la misma carpeta que `freeplay-desktop.exe`.

**Fedora:**

```bash
sudo dnf install mpv yt-dlp ffmpeg pulseaudio-utils
```

> En Fedora, `ffmpeg` completo se obtiene desde RPM Fusion.

**Debian / Ubuntu:**

```bash
sudo apt install mpv yt-dlp ffmpeg pulseaudio-utils
```

> La versión de `yt-dlp` de los repositorios suele quedarse atrás. Si fallan las búsquedas o la reproducción, actualízalo desde Configuración → Diagnóstico, con `pipx install yt-dlp` o desde su página oficial.

### Compilación

- Rust estable (edición 2021) instalado con [rustup](https://rustup.rs).
- Un compilador de C para la versión de SQLite que se compila junto al proyecto (`rusqlite` con `bundled`).

No hacen falta librerías de desarrollo de GTK ni OpenSSL: la interfaz usa OpenGL (`glow`) con soporte X11/Wayland, HTTPS usa `rustls` y el selector de archivos usa el portal de escritorio.

**Fedora:**

```bash
sudo dnf install gcc
```

**Debian / Ubuntu:**

```bash
sudo apt install build-essential pkg-config
```

**Windows:** Visual Studio Build Tools con la carga de trabajo "Desarrollo para el escritorio con C++" (toolchain MSVC), o MinGW-w64 para el toolchain GNU.

## Instalación y compilación

### Linux

```bash
git clone https://github.com/GersonAAM/freeplay-desktop.git
cd freeplay-desktop
cargo build --release
```

El binario queda en `target/release/freeplay-desktop`. Se puede abrir con una búsqueda inicial:

```bash
./target/release/freeplay-desktop "nombre de la canción"
```

### Windows (nativo)

En PowerShell, con Rust y las Build Tools instalados:

```powershell
cargo build --release
```

El ejecutable queda en `target\release\freeplay-desktop.exe`. En las compilaciones release no se abre ventana de consola.

### Windows (compilación cruzada desde Linux)

Instala MinGW-w64 y el target de Rust:

```bash
# Fedora
sudo dnf install mingw64-gcc mingw64-winpthreads-static

# Debian / Ubuntu
sudo apt install gcc-mingw-w64-x86-64

rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

El ejecutable queda en `target/x86_64-pc-windows-gnu/release/freeplay-desktop.exe`.

### Pruebas

```bash
cargo test
```

## Rutas de datos

| Contenido | Linux | Windows |
| --- | --- | --- |
| Base de datos (`musica.db`) y sesión (`session_cache.json`) | `~/.local/share/freeplay/` | `%APPDATA%\freeplay\` |
| Preferencias de escritorio (`preferencias.json`) | `~/.local/share/freeplay/` | `%APPDATA%\freeplay\` |
| Portadas personalizadas | `~/.local/share/freeplay/custom_covers/` | `%APPDATA%\freeplay\custom_covers\` |
| Caché de miniaturas de YouTube | `~/.cache/freeplay/covers/` | `%LOCALAPPDATA%\freeplay\covers\` |
| Copia propia de `yt-dlp`, si se actualiza desde la app | `~/.local/share/freeplay/bin/` | `%APPDATA%\freeplay\bin\` |
| Pistas descargadas offline | `~/.local/share/freeplay/offline/` | `%APPDATA%\freeplay\offline\` |

Las descargas hechas por versiones anteriores en `~/.local/share/termusic/offline/` se siguen leyendo, pero las nuevas se guardan en la carpeta `offline/` de FreePlay.

Los cambios en el esquema de `musica.db` se aplican como migraciones aditivas (columnas nuevas con valor por defecto `NULL`), así que la base sigue siendo compatible con otras aplicaciones que la compartan.

## Autoría y licencia

Desarrollado por **Gerson Aaron Arjona May** ([GersonAAM](https://github.com/GersonAAM)).

Distribuido bajo la licencia MIT. Consulta el archivo [LICENSE](LICENSE) para más detalles.

La interfaz incluye la tipografía [Inter](https://rsms.me/inter/), distribuida bajo la [SIL Open Font License 1.1](assets/fonts/Inter-LICENSE.txt).
