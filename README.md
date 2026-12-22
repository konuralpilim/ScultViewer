# ScultViewer

Native Windows 3D object viewer and previewer in Rust, based on
[sculta](https://github.com/wrong-nebula/sculta).

- **Viewer:** each model opens in its own small window. Rotate, zoom, close. Nothing else.
- **File Explorer:** models get thumbnails, and the Preview pane shows a model you can turn and
  zoom.

![File Explorer with thumbnails of six sample models and a mug in the Preview pane](docs/explorer.png)

![The viewer window showing the mug](docs/viewer.png)

sculta does the 3D work: it reads the files, runs `.sculta` scripts, simplifies large meshes and
draws every frame on the CPU. The viewer is a thin Win32 layer around it, so there is no GPU,
browser or runtime involved.

In Windows the app calls itself **Sculta View**, and its program is `sculta-view.exe`. This is an
unofficial project that uses sculta as a library. The pictures show sculta's own sample models.

## Build

There is no download yet, so build it yourself. You need Rust 1.82 or newer with the MSVC
toolchain, on Windows 10 version 1703 or later. It has only been tested on Windows 11.

```
git clone https://github.com/konuralpilim/ScultViewer
cd ScultViewer
cargo build --release
```

| In `target\release` | with scripts | mesh files only |
|---|---|---|
| `sculta-view.exe` | 5.0 MB | 2.0 MB |
| `sculta_view_shell.dll`, the Explorer add-in | 1.9 MB | 1.9 MB |

`cargo build --release --no-default-features` builds the version for mesh files only. Running
scripts takes sculta's whole modeling kernel, which is most of the size.

## Use

```
sculta-view model.stl                 one window
sculta-view a.glb b.obj c.sculta      three windows, one per model
sculta-view                           pick files in an Open dialog
```

| In a window | |
|---|---|
| drag | rotate (turntable, Z up) |
| wheel, `+` / `-` | zoom, toward the cursor |
| arrow keys | rotate in 15° steps |
| double-click, `Home`, `R` | reset the view |
| `Esc` | close |
| drop files on it | open each in a new window |

It opens `.glb`, `.gltf`, `.obj`, `.stl`, `.3mf`, `.ply` and `.off` files, the other mesh formats
sculta imports (such as `.dae`, `.usdz`, `.x3d` and `.amf`), and `.sculta` scripts. A script may
`load()` and `include()` files from its own folder but not from anywhere else.

### In File Explorer

```
sculta-view --register      add to Explorer
sculta-view --unregister    remove it again
```

- **"Open with"** lists Sculta View for `.glb`, `.gltf`, `.obj`, `.stl`, `.3mf`, `.ply`, `.off` and
  `.sculta`.
- **Thumbnails** of the mesh files appear as icons and in the Details pane.
- **The Preview pane** (Alt+P) shows the selected mesh file as a model to turn and zoom, with the
  same mouse and keys as the window. `Esc` does nothing there.

Keep `sculta-view.exe` and `sculta_view_shell.dll` in one folder, and run `--register` again if you
move them. Registration writes only to your own part of the registry (`HKCU`, no admin rights). A
type that another program already draws thumbnails or previews for stays with that program, and the
default apps you have chosen stay as they are. If nothing else opens a type, Windows uses Sculta
View for it on double-click.

Some files are treated differently:

- `.sculta` scripts get neither thumbnail nor preview: selecting a file should not run code.
- A `.gltf` with its data in other files has no thumbnail, because Explorer hands over only the
  file itself. The Preview pane shows it.
- For a file marked as downloaded from the internet, Windows asks before it shows the preview.

Close the Preview pane before you rebuild. Windows keeps the add-in open while it shows a preview,
and the build cannot replace it then.

## Footprint

Measured on Windows 11 in a 1440×1080 window:

| | `01_steel_flange.glb`, 548 triangles | STL with 200,000 triangles |
|---|---|---|
| Model visible after launch | 0.11 s | 0.47 s |
| Frame while the view moves | 13 ms | 31 ms (simplified copy) |
| Private memory, idle | 9 MB | 48 MB |
| Private memory, peak while turning | 44 MB | 460 MB |

Each window is its own process, so closing it hands everything back to the system.

## How it works

- **One process per model.** Extra files on the command line, from the Open dialog or dropped on a
  window each start another process. A bad file can only take down its own window.
- **The window's thread only handles input and shows finished frames.** Loading, simplifying and
  rendering run in the background, so a heavy model does not freeze the window.
- **Two render workers.** While the view moves, a fast one draws the latest position. Models over
  30,000 triangles are drawn as a copy with 12,000, and if frames still take too long, at a lower
  resolution. Once the input pauses, the other draws the full model at full resolution.
- **Idle means small.** The render threads end 1.5 s after their last frame and take sculta's frame
  buffers with them.
- **The add-in is the same view in a DLL.** Windows runs it in processes of its own, `dllhost.exe`
  for thumbnails and `prevhost.exe` for previews. Nothing runs inside Explorer itself, so a file
  that trips up the importer cannot take Explorer down.

| File | |
|---|---|
| `src/main.rs` | arguments, one process per model |
| `src/lib.rs` | what the viewer and the add-in share |
| `src/register.rs` | registration with Explorer |
| `src/viewer.rs` | the view, as a window or as a pane: input, scheduling frames, painting |
| `src/render.rs` | render workers (latest job wins, exit when idle) |
| `src/tasks.rs` | background threads, and whether all of them have ended |
| `src/model.rs` | loading through sculta, flattening scenes, simplifying |
| `src/thumbnail.rs` | a model as a small picture |
| `src/camera.rs` | turntable camera, framing, zoom to cursor |
| `src/png.rs` | unpacking sculta's frames, which it hands out as PNG only |
| `src/win.rs` | small Win32 helpers: message boxes, the Open dialog |
| `src/addin.rs` | the add-in's file name and class ids |
| `shell/src/lib.rs` | the Explorer add-in: COM classes for thumbnails and previews |

`cargo test --workspace` runs the tests.

## Limits

- sculta imports files of up to 32 MB and 200,000 faces. The window shows its error message for
  anything larger, and such files have no thumbnail.
- It shows what sculta's preview renderer draws: material colors, but no textures.
- Frames are at most 2048 pixels each way. Larger windows show them enlarged.

## License

[GPL-3.0-or-later](LICENSE). sculta is GPL-3.0-or-later and is linked into both the viewer and the
add-in.
