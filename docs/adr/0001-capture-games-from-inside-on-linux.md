# Capture games on Linux with our own Vulkan layer, not the portal

On KDE Wayland + NVIDIA, Nightcap captures a Game's frames with its own thin implicit Vulkan layer, the same mechanism Steam recording uses. The layer is passive outside processes that have SteamAppId set. It copies each frame and passes the dmabuf to the Nightcap process, which encodes it with NVENC. We chose this because the screen-capture routes fail a background recorder that has to start silently, every time, for every game: the portal needs a prompt and KDE often forgets the grant (bug 504931), and KMS grab needs a privileged helper. The layer needs neither, and it records only the game's own frames, so alt-tab never puts the desktop in the footage. On Windows the same goals are met from outside the game with Windows.Graphics.Capture on the game's window, so there's nothing in-process there.

## Considered Options

- **xdg-desktop-portal ScreenCast of the monitor**: standard, but it prompts, the restore token is unreliable on KDE, and it records the desktop on alt-tab.
- **KMS grab (gpu-screen-recorder's route)**: no prompt, but it needs a setcap/root helper and can't run in the isolated validation session.
- **libobs or gpu-screen-recorder as the engine**: their Linux capture is one of the two routes above.
- **Encoding inside the game, like Steam**: no cross-process GPU sharing, but CUDA and FFmpeg would load into every game (32-bit ones included), and an encoder crash would take the game down.

## Consequences

- Only games that render through Vulkan are covered (Proton's DXVK and VKD3D included). Native OpenGL and WineD3D games need another route, still to be decided.
- Our code is loaded into every Steam game. `NIGHTCAP_DISABLE=1` in a game's launch options keeps the layer out completely, for games whose anti-cheat objects.
- The Steam runtime container (pressure-vessel) has to pick up the host's implicit layer, and the layer ships in 64- and 32-bit builds.
