<div align="center">

<img src="assets/the-box.svg" width="96" alt="Logo de The Box">

# The Box: Xbox Cloud Gaming y Remote Play en Linux, a 60 FPS

**Juega a tus juegos de Xbox en Linux. Si un juego va a 30 FPS, The Box lo muestra a 60.**

[![Descargar](https://img.shields.io/github/v/release/soyangelromero/the-box?label=descargar&color=107c10)](https://github.com/soyangelromero/the-box/releases/latest)
[![CI](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml/badge.svg)](https://github.com/soyangelromero/the-box/actions/workflows/ci.yml)
[![Licencia MIT](https://img.shields.io/badge/licencia-MIT-blue)](LICENSE)

[English](README.md) · **Español**

[Míralo a 60 FPS](#de-30-fps-a-60) · [Instalar](#instalar) · [Preguntas](#preguntas) · [Atajos](#atajos)

![The Box, una app de Xbox para Linux, con Grand Theft Auto VI elegido en la pantalla de inicio](docs/assets/home.jpg)

</div>

The Box es una app gratuita para jugar a Xbox en un PC con Linux. Puedes jugar desde la nube con Xbox Cloud Gaming (xCloud) y Game Pass, o en tu propia consola desde otra habitación con Remote Play. Es una app de verdad, no una página web: ábrela, coge el mando y juega.

## De 30 FPS a 60

Muchos juegos de consola van a 30 imágenes por segundo, y se nota al girar la cámara o al conducir rápido. The Box mira dos imágenes, calcula qué se ha movido y dibuja la que falta en medio. Se conoce como **generación de fotogramas** (*frame generation*) y aquí ya viene incluida: está activada desde el principio y funciona con los juegos de la nube y con tu consola.

![Grand Theft Auto VI en Linux: a la izquierda a 30 FPS y a la derecha a 60 FPS con The Box](docs/assets/gta-vi.gif)

*Grand Theft Auto VI desde una Xbox, en cámara lenta. Izquierda: lo que envía la consola. Derecha: lo que muestra The Box.*

### GTA VI a 60 FPS

Grand Theft Auto VI es el juego con el que ajustamos esta función. Estas cifras son de una partida real por Remote Play, en un PC pequeño con un Intel Core i3-N300 y sin tarjeta gráfica dedicada:

| | Imágenes por segundo |
| --- | --- |
| Las que envía la consola | De 25 a 29 |
| Las que se ven en pantalla | **60** |

![GTA VI con las estadísticas de The Box, que muestran 29 FPS convertidos en 60](docs/assets/stats.jpg)

También cuida lo que suele parpadear con la generación de fotogramas: los giros rápidos, los faros de los coches de noche y los textos que el juego pone en pantalla.

### Qué puedes esperar

- **Se activa o desactiva con `F10`** en cualquier momento, para comparar o quedarte con lo que más te guste
- **Añade un poco de retraso**, entre 20 y 45 ms. En un juego de historia apenas lo notarás. En uno competitivo de disparos quizá prefieras apagarlo
- **Los juegos que ya van a 60 FPS se quedan como están**
- **No es perfecto.** Algo muy rápido y muy cercano puede verse raro un instante
- **Cierra los programas pesados mientras juegas.** Comparten la gráfica con el juego

## Qué puedes hacer

- **Jugar desde la nube** con Game Pass, o con juegos tuyos que lo permitan
- **Jugar en tu propia Xbox** desde el PC, y encenderla desde la app
- **Usar solo el mando**, desde el sofá, también en los menús. La vibración también funciona
- **Hablar con tus amigos**, sin eco ni ruido en tu voz
- **Dictar los mensajes** en vez de escribirlos, sin que tu voz salga de tu PC
- **Escribir con tu teclado** cuando un juego pide un nombre o un mensaje, en la nube o en tu propia Xbox
- **Ver cómo va tu conexión**: ping, FPS, datos perdidos y más
- **Elegir el servidor más cercano**, medido desde tu casa
- **Usarla en español, inglés o portugués de Brasil**

![Eligiendo GTA VI en The Box y abriendo los ajustes de generación de fotogramas](docs/assets/tour.gif)

| Tus juegos | Ajustes |
| --- | --- |
| ![Biblioteca de Game Pass en The Box para Linux](docs/assets/library.jpg) | ![Ajustes de imagen con la fluidez extra activada](docs/assets/settings.jpg) |

## Instalar

The Box funciona en **Arch Linux**, **Debian 13**, **Ubuntu 26.04** y **Fedora**, y en los sistemas basados en ellos. Abre una terminal y sigue estos dos pasos.

**1. Instala lo que necesita**

Arch Linux, Omarchy, CachyOS, EndeavourOS, Manjaro:

```bash
sudo pacman -S --needed gtk4 libnice gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va gst-libav
```

Debian 13, Ubuntu 26.04:

```bash
sudo apt install curl libgtk-4-1 gstreamer1.0-nice gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-pipewire gstreamer1.0-pulseaudio va-driver-all
```

Fedora (la primera línea añade [RPM Fusion](https://rpmfusion.org), que tiene el decodificador de vídeo):

```bash
sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm
sudo dnf install gtk4 libnice-gstreamer1 gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugin-libav libavcodec-freeworld pipewire-gstreamer mesa-va-drivers-freeworld
```

**2. Descarga e instala The Box**

```bash
cd /tmp
curl -L https://github.com/soyangelromero/the-box/releases/latest/download/the-box-linux-x86_64.tar.gz | tar xz
sh the-box/install.sh
```

Ahora abre **The Box** desde el menú de aplicaciones e inicia sesión con tu cuenta de Microsoft. Para actualizarla, repite el paso 2.

<details>
<summary>¿Funcionará en mi Linux? Y cómo compilarla tú mismo</summary>

Necesita un PC de 64 bits, Wayland, GTK 4.16 o posterior, GStreamer 1.24 o posterior y glibc 2.39 o posterior. **Ubuntu 24.04 y Linux Mint 22 son demasiado antiguos.**

Cada versión se instala en Arch Linux, Debian 13, Ubuntu 26.04 y Fedora con una comprobación automática de que no le falta nada. Con partidas reales solo se ha probado en [Omarchy](https://omarchy.org), que se basa en Arch, con gráfica Intel. Si algo falla en el tuyo, [avísanos](https://github.com/soyangelromero/the-box/issues).

Con Rust, un compilador de C y los paquetes de desarrollo de GTK 4 y GStreamer instalados:

```bash
git clone https://github.com/soyangelromero/the-box.git
cd the-box
bash build.sh
tar -xzf ../the-box-linux-x86_64.tar.gz -C /tmp
sh /tmp/the-box/install.sh
```

</details>

<details>
<summary>Desinstalar</summary>

```bash
rm -r ~/.local/share/the-box ~/.cache/the-box
rm ~/.local/bin/the-box ~/.local/share/applications/com.thebox.app.desktop
```

Esto también borra tus ajustes y cierra tu sesión.

</details>

## Preguntas

### ¿Puedo jugar a juegos de Xbox en Linux?

Sí. El juego funciona en los servidores de Xbox o en tu consola, y The Box lo muestra en tu PC. Por eso no necesitas un ordenador potente.

### ¿Puedo jugar a GTA VI en Linux?

Sí, si tienes el juego en tu Xbox. Conéctate a la consola con Remote Play y The Box lo muestra a 60 FPS.

### ¿Necesito Game Pass?

Para jugar desde la nube necesitas un [plan que lo incluya, o un juego que lo permita](https://www.xbox.com/play). Para jugar en tu propia Xbox con Remote Play, no.

### ¿Cómo me conecto a mi Xbox?

En la consola, abre **Configuración → Dispositivos y conexiones → Características remotas** y actívalas. Después inicia sesión en The Box con la misma cuenta y tu consola aparecerá en la pantalla de inicio.

### ¿Puedo escribir o dictar en Remote Play?

Sí. Abre el teclado en la Xbox, pulsa `Ctrl + Mayús + T` y escribe o dicta. El texto llega a la consola a través de los servidores de Xbox, pero tu voz se queda en tu PC. Si un juego usa un teclado propio, puede que el texto no le llegue.

### ¿Qué tarjeta gráfica necesito?

Basta con una integrada. Está probada en Intel. En AMD también debería funcionar, pero nadie lo ha confirmado aún: [cuéntanoslo](https://github.com/soyangelromero/the-box/issues) si la pruebas.

### ¿Funciona en Windows?

Esta versión no. La [app antigua de Windows](https://github.com/soyangelromero/the-box/releases/tag/v0.1.4) todavía se puede descargar, pero ya no se actualiza y no tiene generación de fotogramas.

### ¿Es seguro iniciar sesión?

Inicias sesión en la página de Microsoft, así que The Box nunca ve tu contraseña. Tu sesión se queda en tu ordenador, en un archivo que solo tu usuario puede leer, y se borra al cerrar sesión. El código está abierto para que cualquiera lo revise.

## Atajos

| Teclas | Qué hacen |
| --- | --- |
| `F10` | Activar o desactivar los 60 FPS |
| `Ctrl + Mayús + S` | Mostrar las estadísticas |
| `Ctrl + Mayús + M` | Encender o apagar el micrófono |
| `Ctrl + Mayús + T` | Escribir o dictar en tu Xbox, en Remote Play |
| `F9` | Ajustes |
| `F11` | Pantalla completa |
| `Ctrl + F` | Buscar un juego |
| `Esc` | Volver. Durante un juego, púlsala dos veces para salir |

**Con el mando:** `A` selecciona, `B` vuelve, `LB` y `RB` cambian de sección e `Y` busca. Durante un juego, mantén **Vista** y **Menú** un segundo para abrir la barra de arriba.

## Si algo va mal

| Qué pasa | Qué probar |
| --- | --- |
| El juego no llega a 60 FPS | Pulsa `Ctrl + Mayús + S`. En FPS deben salir dos números, como `30 → 60`. Si no, pulsa `F10` |
| Algo parpadea | Pulsa `F10`. Si deja de hacerlo, [cuéntanos](https://github.com/soyangelromero/the-box/issues) en qué juego fue |
| No hay imagen o va a tirones | Ejecuta `~/.local/bin/the-box --check` en una terminal. `Decoder` debe empezar por `va` |
| No aparece mi consola | Comprueba que es la misma cuenta y que las características remotas están activadas |
| Los auriculares suenan peor con el micrófono encendido | Pasa con Bluetooth. Elige otro micrófono en **Ajustes → Voz** |

## Ayuda al proyecto

Si te gusta The Box, **deja una estrella ⭐** para que más gente la encuentre. También puedes [avisar de un problema o proponer una idea](https://github.com/soyangelromero/the-box/issues), o [ayudar con el código](CONTRIBUTING.md). Está escrita en Rust con GTK4 y GStreamer.

---

[Licencia MIT](LICENSE) · [Cambios](CHANGELOG.md) · [Seguridad](SECURITY.md)

The Box no es una app oficial. Microsoft, Xbox y Rockstar Games no la patrocinan ni le dan soporte, y los juegos que se ven pertenecen a sus dueños. El texto usa [Selawik](https://github.com/microsoft/Selawik) (SIL OFL) y los iconos son [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) (MIT). El dictado usa [TinyASR](https://github.com/dkaraush/tinyasr) (Apache 2.0).
