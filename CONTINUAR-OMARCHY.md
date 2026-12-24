# Continuar The Box en Omarchy

Esta carpeta es la copia de desarrollo. Ábrela directamente en tu editor.
Git conserva main en 381bc25, las etiquetas y el remoto público original.
Los cambios posteriores están en el directorio de trabajo, incluidos archivos
nuevos sin seguimiento. No ejecutes git clean, reset --hard ni descartes
los cambios. Guarda una rama local antes de integrar cambios de GitHub.

    git status -uall
    git switch -c dev/omarchy
    git add -A
    git diff --cached --stat

Si quieres conservar esta instantánea como punto de partida, revisa el
contenido y ejecuta git commit -m "Checkpoint Windows updates and Omarchy port".
La copia no incluye credenciales. No hace falta conectarse a GitHub para abrirla.

## Compilar e instalar en x86-64

Usa Rust estable con Cargo, un enlazador C, Git y Chromium. Si faltan,
puedes instalar las herramientas con sudo pacman -S --needed base-devel git chromium rust
(omite rust si ya usas rustup con stable). Ejecuta desde esta carpeta como usuario normal.

    bash linux/build.sh
    mkdir -p ../prueba-omarchy
    tar -xzf ../the-box-omarchy-x86_64.tar.gz -C ../prueba-omarchy
    cd ../prueba-omarchy/the-box-omarchy
    ./the-box --check
    ./install.sh
    ~/.local/bin/the-box

El script reemplaza el archivo de distribución en la carpeta superior.
Para actualizar, cierra la app, vuelve al proyecto y repite los pasos.
Conserva separadas la carpeta de desarrollo y la instalación.

## Dónde trabajar

- linux/src/main.rs inicia Chromium en modo aplicación con perfil independiente.
- linux/extension contiene el manifiesto y el adaptador de configuración.
- linux/build.sh empaqueta los scripts compartidos de assets/js y adapta el panel.
  Edita los originales y vuelve a compilar. Comprueba las sustituciones del script
  cuando cambies las plantillas o traducciones.
- linux/README.md describe la instalación, el perfil y la desinstalación.
- Cargo.toml y src en la raíz corresponden a Windows. README.md, docs/,
  CHANGELOG.md, CONTRIBUTING.md y SECURITY.md documentan ese cliente.
- El trabajo local incluye F9, idiomas, recuperación WebRTC, estadísticas
  e historial, optimizaciones y pruebas. Revisa git status -uall.

## Pruebas desde la raíz

    cargo fmt --manifest-path linux/Cargo.toml --check
    cargo clippy --manifest-path linux/Cargo.toml --locked -- -D warnings
    deps=$(mktemp -d)
    npm install --prefix "$deps" --ignore-scripts --no-audit --no-fund jsdom@26.1.0
    NODE_PATH="$deps/node_modules" node --test tests/*.test.cjs

Las pruebas web usan Node 20 o superior y npm. Cubren los scripts compartidos.
El chequeo --check verifica archivos y navegador, no prueba una partida.

## Próxima sesión

En Linux bajo WSL se compiló el lanzador y se probó F9 y la persistencia
del HUD con Chrome for Testing y una página simulada. Queda pendiente:

1. Abrir desde el menú en Omarchy con Wayland. Verificar inicio de sesión,
   F9, F11, mandos físicos y persistencia tras reiniciar.
2. Probar una partida real de Cloud Gaming y Remote Play. Verificar selección
   de región, audio, vídeo, latencia, pérdida de paquetes y reconexión.
3. Medir CPU y memoria de todo el árbol de Chromium y comprobar decodificación
   por hardware. Registrar GPU, versión de Chromium y resolución de transmisión.
4. Revisar los límites del modo moderno. La extensión solo corre en play.xbox.com.
   No están implementados Better xCloud clásico, XInput, sondeos nativos de
   regiones ni las herramientas de memoria de Windows.

No se incluyen sesiones, perfiles, dependencias instaladas ni compilaciones.
