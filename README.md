# SVCraft

SVCraft draws Minecraft's world with its own renderer, written from scratch in Rust and Vulkan.
Your normal Minecraft keeps running next to it with your account, your mods, your HUD and your menus. SVCraft replaces
only the part that draws the world.

**This is an early version.** Please read [What to know first](#what-to-know-first).

![A lake between hills, drawn by SVCraft](docs/scene.png)

## What to know first

- **Windows only**, 64-bit.
- **Minecraft Java 1.21.11 only**, with Fabric.
- **Tested on one computer** with one NVIDIA card (RTX 5080). AMD and Intel cards are untested and may not work.
- **Some servers may not allow it.** Your Minecraft still does all the talking to the server, but SVCraft is a client
  modification, and each server has its own rules. Check them first. I can't promise that it's safe on any server.
- Minecraft keeps running in the background, so this needs more memory and more graphics power than Minecraft
  alone. It's meant for computers with some to spare, not for rescuing a slow one.

## Install

1. Install [Fabric](https://fabricmc.net/use/installer/) for Minecraft 1.21.11 and put
   [Fabric API](https://modrinth.com/mod/fabric-api) in your `mods` folder.
2. Download `svcraft-0.1.0.jar` from the [latest release](https://github.com/mattiasrup-del/svcraft/releases)
   and put it in the same folder.
3. Join a world and press **F8**. SVCraft opens in its own window. Leave Minecraft's window open behind it.

Press **F8** again or close SVCraft's window to go back to normal Minecraft.

| Key | |
|---|---|
| F8 | start or stop SVCraft (change it in Minecraft's controls) |
| F10 | show fps and other numbers |
| F11 | fullscreen |

If SVCraft can't start, it says why in the chat and Minecraft goes on drawing the world itself. More details are in
`svcraft/log.txt` in your Minecraft folder.

## What doesn't work yet

- Sun, moon, stars and the sunset glow are missing. The sky is a plain gradient that follows the time of day.
- Shader packs. Turn them off first.
- Mods that add blocks. SVCraft notices them and doesn't start.
- Mods that change how the ground, water or sky is drawn have no effect.
- View bobbing moves only your hand, not the world.
- Name tags don't show through walls. Minecraft shows them faintly.
- The crosshair is always white, and the edges of the screen don't get darker at night.

## Speed

Measured on one computer, with a GeForce RTX 5080, at 1920x1080 with 329 chunks loaded (view distance 8) and mobs, items
and hand being drawn:

| | average fps | slowest 1% of frames |
|---|---|---|
| Four places in normal terrain | 2,576 to 4,312 | 392 to 547 |

This is SVCraft's own benchmark. It turns the camera for 8 seconds without showing the pictures on a screen, and
another program was using the graphics card heavily at the same time. Minecraft draws mobs, hand and HUD at its own,
lower speed next to it, so those move less smoothly than the world. Your numbers will be different.

## How it works

The mod hands the world to SVCraft over a connection that never leaves your computer. SVCraft turns it into geometry on
several threads and draws it with Vulkan. Minecraft skips its own ground and sky, and draws only mobs, chests, particles,
your hand, the HUD and the menus. Those pictures are shared directly on the graphics card, together with how far away
each pixel is. That lets SVCraft hide a mob behind a wall just as Minecraft would.

The program is inside the mod. On first use it's unpacked to `svcraft/0.1.0/` in your Minecraft folder, and it only runs
if it's exactly the file the mod was built with. It isn't code-signed, so Windows or your antivirus may warn about it.
No Minecraft files come with SVCraft. It reads block shapes and textures from your own installed game.

SVCraft collects nothing and connects to nothing except the mod on your own computer.

## Building

You need Rust, mingw-w64, and a Windows computer with [Prism Launcher](https://prismlauncher.org) and a Fabric 1.21.11 instance
that has been started once.

```
./build-exe.sh
powershell -File bridge\build.ps1 -Instance "name of your instance"
```

The mod ends up in `dist`.

| Folder | |
|---|---|
| `bridge` | the Fabric mod |
| `crates/app` | the window, input, and the link to the mod |
| `crates/render` | the Vulkan renderer |
| `crates/mesh` | turns blocks into geometry |
| `crates/assets` | reads block models and textures from your game and resource packs |
| `crates/world` | chunks and light |
| `crates/net` | reads Minecraft's data format |
| `crates/core` | shared types |

## Support

SVCraft is free. If you like it, you can [buy me a coffee](https://buymeacoffee.com/MRuprecht).

## License

[GPL-3.0](LICENSE), with an [extra permission](LICENSE-EXCEPTION) that lets modified versions be shared even though they run
inside Minecraft, which is closed source. The libraries it uses are listed in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).

NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.
