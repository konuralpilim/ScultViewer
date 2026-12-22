//! Loading models through sculta: mesh files via its converter, `.sculta` scripts via its
//! language, all flattened into the one mesh its renderer draws.

use sculta_core::convert::{load_scene_from_bytes, load_scene_from_file, ConvertOptions, Format};
use sculta_core::instancing::Trs;
use sculta_core::{PolyMesh, Scene};
use std::path::Path;
use std::sync::Arc;

/// Mesh files: what Explorer shows thumbnails and previews of.
pub const MESH_EXTENSIONS: &[&str] = &["glb", "gltf", "obj", "stl", "3mf", "ply", "off"];
/// Everything the viewer opens: what it is listed for under "Open with".
#[cfg(feature = "scripts")]
pub const EXTENSIONS: &[&str] = &["glb", "gltf", "obj", "stl", "3mf", "ply", "off", "sculta"];
#[cfg(not(feature = "scripts"))]
pub const EXTENSIONS: &[&str] = MESH_EXTENSIONS;

/// sculta refuses larger files.
pub const MAX_FILE_BYTES: u64 = 32 << 20;

pub struct Model {
    pub mesh: Arc<PolyMesh>,
    pub triangles: usize,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// Load a mesh file, or run a `.sculta` script and take what it builds.
pub fn load(path: &Path) -> Result<Model, String> {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sculta"))
    {
        finish(eval_script(path)?)
    } else {
        load_mesh(path)
    }
}

/// Load a mesh file. The Explorer add-in calls this directly, so it links without sculta's
/// scripting half.
pub fn load_mesh(path: &Path) -> Result<Model, String> {
    let loaded = load_scene_from_file(path, None, &ConvertOptions::default());
    finish(loaded.map_err(|e| e.to_string())?.scene)
}

/// Load a mesh from a file's contents alone. A `.gltf` that keeps its data in other files
/// cannot be loaded this way.
pub fn load_mesh_bytes(file: &[u8]) -> Result<Model, String> {
    let loaded = load_scene_from_bytes(file, format_of(file), &ConvertOptions::default());
    finish(loaded.map_err(|e| e.to_string())?.scene)
}

/// Tell a mesh file's format from how it begins. Explorer passes contents without a name.
fn format_of(file: &[u8]) -> Format {
    if file.starts_with(b"glTF") {
        return Format::Glb;
    }
    if file.starts_with(b"PK\x03\x04") {
        return Format::ThreeMf;
    }
    // Binary STL has no signature, but the triangle count at byte 80 implies its length.
    if let Some(&[a, b, c, d]) = file.get(80..84) {
        if file.len() as u64 == 84 + 50 * u64::from(u32::from_le_bytes([a, b, c, d])) {
            return Format::Stl;
        }
    }
    // The rest is text. Go by its first word, past any byte order mark and comments.
    let text = file.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(file);
    let line = text
        .split(|&b| b == b'\n' || b == b'\r')
        .map(<[u8]>::trim_ascii)
        .find(|line| !line.is_empty() && !line.starts_with(b"#"))
        .unwrap_or_default();
    match line
        .split(u8::is_ascii_whitespace)
        .next()
        .unwrap_or_default()
    {
        b"ply" => Format::Ply,
        b"solid" => Format::Stl,
        // Also COFF, NOFF and so on, which add colours or normals.
        word if word.ends_with(b"OFF") => Format::Off,
        word if word.starts_with(b"{") => Format::Gltf,
        _ => Format::Obj,
    }
}

fn finish(scene: Scene) -> Result<Model, String> {
    let mesh = flatten(scene)?;
    let triangles = triangle_count(&mesh);
    let bb = mesh.aabb();
    let (min, max) = (
        [bb.min.x, bb.min.y, bb.min.z],
        [bb.max.x, bb.max.y, bb.max.z],
    );
    if !min.iter().chain(&max).all(|v| v.is_finite()) {
        return Err("the model has no finite extent".into());
    }
    Ok(Model {
        mesh: Arc::new(mesh),
        triangles,
        min,
        max,
    })
}

#[cfg(not(feature = "scripts"))]
fn eval_script(_: &Path) -> Result<Scene, String> {
    Err("this build of Sculta View cannot run .sculta scripts (built without the \"scripts\" feature)".into())
}

/// Run a Sculta-Pipe script. It may `load()` and `include()` files from its own folder, nowhere
/// else.
#[cfg(feature = "scripts")]
fn eval_script(path: &Path) -> Result<Scene, String> {
    let src = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut scene = Scene::new();
    // Show what the script builds even if it is not a watertight solid.
    scene.strict_manifold = false;
    if let Some(dir) = path.parent() {
        // sculta resolves load() paths against the working directory. This process
        // shows exactly one model, so pointing it at the script's folder is safe.
        let _ = std::env::set_current_dir(dir);
        scene.fs_import_root = Some(dir.to_path_buf());
    }
    sculta_lang::eval_script_typed(&mut scene, sculta_lang::Dialect::Pipe, &src)
        .map_err(|e| e.to_string())?;
    Ok(scene)
}

/// Every placed part and instance, in world space, as one mesh. Unlike
/// `Scene::merged_scene_mesh` this leaves out parts a script only used as tools (cut away,
/// unioned into another part), as they are not the model, and copies no mesh it can move.
fn flatten(scene: Scene) -> Result<PolyMesh, String> {
    let collect = |skip_tools: bool| -> Vec<(Arc<PolyMesh>, Trs)> {
        scene
            .placed_nodes()
            .filter(|n| !(skip_tools && scene.is_consumed_operand(n.name)))
            .map(|n| (Arc::clone(n.mesh), n.trs))
            .collect()
    };
    let mut nodes = collect(true);
    if nodes.is_empty() {
        nodes = collect(false);
    }
    // Without the scene, each part's mesh is usually uniquely owned and moves out uncopied.
    drop(scene);

    let mut out: Option<PolyMesh> = None;
    for (mesh, trs) in nodes {
        let mesh = if trs.is_identity() {
            Arc::unwrap_or_clone(mesh)
        } else {
            trs.transform_mesh(&mesh)
        };
        match &mut out {
            None => out = Some(mesh),
            Some(acc) => acc.append_mesh(&mesh),
        }
    }
    match out {
        Some(mesh) if !mesh.faces.is_empty() => Ok(mesh),
        _ => Err("the file contains no surfaces to show".into()),
    }
}

pub fn triangle_count(mesh: &PolyMesh) -> usize {
    mesh.faces
        .iter()
        .map(|f| f.verts.len().saturating_sub(2))
        .sum()
}

/// A lighter copy for drawing while the view moves, made with sculta's QEM decimation.
pub fn simplify(mesh: &PolyMesh, triangles: usize) -> Option<PolyMesh> {
    let lod = sculta_core::ops::decimate_mesh(mesh, 1.0, Some(triangles), 0).ok()?;
    (triangle_count(&lod) < triangle_count(mesh)).then_some(lod)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use sculta_core::convert::export_loaded_to_bytes;

    const BOX: &str = "v 0 0 0\nv 1 0 0\nv 1 2 0\nv 0 2 0\nv 0 0 3\nv 1 0 3\nv 1 2 3\nv 0 2 3\n\
        f 4 3 2 1\nf 5 6 7 8\nf 1 2 6 5\nf 2 3 7 6\nf 3 4 8 7\nf 4 1 5 8\n";

    /// A box, saved by sculta as `format`.
    pub fn box_file(format: Format) -> Vec<u8> {
        let options = ConvertOptions::default();
        let scene = load_scene_from_bytes(BOX.as_bytes(), Format::Obj, &options).expect("load");
        export_loaded_to_bytes(&scene, format, &options)
            .expect("export")
            .0
    }

    #[test]
    fn opens_every_mesh_format() {
        for ext in MESH_EXTENSIONS {
            let format = Format::from_extension(ext).expect("known extension");
            let name = format!("sculta-view-{}.{ext}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, box_file(format)).expect("write");
            let model = load(&path);
            let _ = std::fs::remove_file(&path);
            let model = model.unwrap_or_else(|e| panic!(".{ext}: {e}"));
            assert_eq!(model.triangles, 12, ".{ext}");
        }
    }

    /// The only test to run scripts, because that changes the working directory.
    #[cfg(feature = "scripts")]
    #[test]
    fn scripts_read_files_from_their_own_folder_only() {
        let outside = std::env::temp_dir().join(format!("sculta-view-{}", std::process::id()));
        let inside = outside.join("inside");
        std::fs::create_dir_all(&inside).expect("folder");
        for folder in [&outside, &inside] {
            std::fs::write(folder.join("box.obj"), BOX).expect("write");
            std::fs::write(folder.join("lib.sculta"), "size = 2").expect("write");
        }
        let script = inside.join("part.sculta");
        let run = |source: &str| {
            std::fs::write(&script, source).expect("write");
            load(&script).map(|model| model.triangles)
        };
        let absolute = outside
            .join("box.obj")
            .display()
            .to_string()
            .replace('\\', "/");
        let results = [
            run("part = box(1, 2, 3)"),
            run("part = load(\"box.obj\")"),
            run("include(\"lib.sculta\")\npart = box(1, size, 3)"),
            run("part = load(\"../box.obj\")"),
            run("include(\"../lib.sculta\")\npart = box(1, 2, 3)"),
            run(&format!("part = load(\"{absolute}\")")),
        ];
        let _ = std::env::set_current_dir(std::env::temp_dir());
        let _ = std::fs::remove_dir_all(&outside);
        assert_eq!(results[..3], [Ok(12), Ok(12), Ok(12)]);
        assert!(results[3..].iter().all(Result::is_err), "{results:?}");
    }

    #[test]
    fn loads_every_mesh_format_from_its_contents_alone() {
        for ext in MESH_EXTENSIONS {
            let format = Format::from_extension(ext).expect("known extension");
            let model =
                load_mesh_bytes(&box_file(format)).unwrap_or_else(|e| panic!(".{ext}: {e}"));
            assert_eq!(model.triangles, 12, ".{ext}");
        }
    }

    #[test]
    fn recognizes_the_text_formats_other_spellings() {
        for (text, ext) in [
            ("solid part\n facet normal 0 0 1\n", "stl"),
            ("# made by hand\r\n\r\nCOFF\r\n8 6 0\r\n", "off"),
            ("OFF 8 6 0\n", "off"),
            ("\u{feff}{ \"asset\": {} }", "gltf"),
            ("# Blender\nmtllib solid.mtl\nv 0 0 0\n", "obj"),
        ] {
            assert_eq!(format_of(text.as_bytes()).extension(), ext, "{text:?}");
        }
    }
}
