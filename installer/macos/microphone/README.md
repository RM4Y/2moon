# 2moon Microphone (macOS)

Virtual microphone of the macOS host: the client's microphone is played into it,
and applications record it as the input "2moon Microphone".

`BlackHole.c` is the unmodified driver of [BlackHole](https://github.com/ExistentialAudio/BlackHole)
0.7.1 (commit `6008d29`), GPL-3.0 (`LICENSE-BlackHole`), built with its own
compile-time options: one channel, named "2moon Microphone", its own bundle id.

Built by `scripts/build-mic-driver-macos.sh` (signed ad hoc), shipped inside
`2moon.app/Contents/Resources/`, installed from the app (Hôte › Informations ›
« Installer le micro virtuel ») into `/Library/Audio/Plug-Ins/HAL/`.
