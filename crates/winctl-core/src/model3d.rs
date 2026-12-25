use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::error::{Result, WinCtlError};
use crate::win32::init_dpi_awareness;

#[derive(Clone)]
struct Texture {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

impl Texture {
    #[inline]
    fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        if self.w <= 1 || self.h <= 1 {
            return [
                self.rgba[0] as f32,
                self.rgba[1] as f32,
                self.rgba[2] as f32,
                self.rgba[3] as f32,
            ];
        }
        let uu = u.rem_euclid(1.0) * (self.w as f32 - 1.0);
        let vv = v.rem_euclid(1.0) * (self.h as f32 - 1.0);
        let x0 = uu.floor() as usize;
        let y0 = vv.floor() as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = uu - x0 as f32;
        let fy = vv - y0 as f32;
        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;

        let i00 = (y0 * self.w + x0) * 4;
        let i10 = (y0 * self.w + x1) * 4;
        let i01 = (y1 * self.w + x0) * 4;
        let i11 = (y1 * self.w + x1) * 4;
        let d = &self.rgba;

        [
            d[i00] as f32 * w00 + d[i10] as f32 * w10 + d[i01] as f32 * w01 + d[i11] as f32 * w11,
            d[i00 + 1] as f32 * w00
                + d[i10 + 1] as f32 * w10
                + d[i01 + 1] as f32 * w01
                + d[i11 + 1] as f32 * w11,
            d[i00 + 2] as f32 * w00
                + d[i10 + 2] as f32 * w10
                + d[i01 + 2] as f32 * w01
                + d[i11 + 2] as f32 * w11,
            d[i00 + 3] as f32 * w00
                + d[i10 + 3] as f32 * w10
                + d[i01 + 3] as f32 * w01
                + d[i11 + 3] as f32 * w11,
        ]
    }
}

#[derive(Clone, Copy)]
struct SkinnedVertex {
    pos: [f32; 3],
    norm: [f32; 3],
    uv: [f32; 2],
    bones: [u16; 4],
    weights: [f32; 4],
}

#[derive(Clone, Copy)]
struct TriIdx {
    i: [u32; 3],
    diff_tex: usize,
    shad_tex: Option<usize>,
    base_color: [u8; 4],
    is_face_or_eye: bool,
    alpha_blend: bool,
    mul_blend: bool,
    unlit: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FormMode {
    Full = 0,
    Chibi = 1,
    Bust = 2,
}

impl FormMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Chibi,
            2 => Self::Bust,
            _ => Self::Full,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BoneRole {
    None,
    Hip,
    Waist,
    Spine,
    Chest,
    Neck,
    Head,
    ShoulderL,
    ShoulderR,
    ArmL,
    ArmR,
    ElbowL,
    ElbowR,
    WristL,
    WristR,
    SleeveL,
    SleeveR,
    EarL(u8),
    EarR(u8),
    Tail(u8),
    RibbonL(u8),
    RibbonR(u8),
    HairSideL(u8),
    HairSideR(u8),
    HairBangs,
    HairBack(u8),
    Skirt(u8),
    Mantle(u8),
    ThighL,
    ThighR,
    AnkleL,
    AnkleR,
    EyeL,
    EyeR,
    CheekL,
    CheekR,
    Chin,
}

#[derive(Clone, Copy)]
struct Bone {
    parent: i32,
    pivot: [f32; 3],
    role: BoneRole,
    side_sign: f32, // +1.0 if pivot.x >= center_x, -1.0 if pivot.x < center_x
}

#[derive(Clone, Copy)]
struct Mat34 {
    // 3x4 row-major affine matrix
    m: [[f32; 4]; 3],
}

impl Mat34 {
    const IDENTITY: Self = Self {
        m: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
    };

    #[inline]
    fn mul(&self, b: &Self) -> Self {
        let a = &self.m;
        let b = &b.m;
        let mut r = [[0.0f32; 4]; 3];
        for i in 0..3 {
            for j in 0..3 {
                r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
            r[i][3] = a[i][0] * b[0][3] + a[i][1] * b[1][3] + a[i][2] * b[2][3] + a[i][3];
        }
        Self { m: r }
    }

    #[inline]
    fn from_uniform_scale_pivot(pivot: [f32; 3], s: f32) -> Self {
        let px = pivot[0];
        let py = pivot[1];
        let pz = pivot[2];
        Self {
            m: [
                [s, 0.0, 0.0, px - s * px],
                [0.0, s, 0.0, py - s * py],
                [0.0, 0.0, s, pz - s * pz],
            ],
        }
    }

    #[inline]
    fn from_euler_pivot(pivot: [f32; 3], rx: f32, ry: f32, rz: f32) -> Self {
        // R = Rz * Ry * Rx around pivot
        let (sx, cx) = rx.sin_cos();
        let (sy, cy) = ry.sin_cos();
        let (sz, cz) = rz.sin_cos();

        let r00 = cz * cy;
        let r01 = cz * sy * sx - sz * cx;
        let r02 = cz * sy * cx + sz * sx;

        let r10 = sz * cy;
        let r11 = sz * sy * sx + cz * cx;
        let r12 = sz * sy * cx - cz * sx;

        let r20 = -sy;
        let r21 = cy * sx;
        let r22 = cy * cx;

        let px = pivot[0];
        let py = pivot[1];
        let pz = pivot[2];

        Self {
            m: [
                [r00, r01, r02, px - (r00 * px + r01 * py + r02 * pz)],
                [r10, r11, r12, py - (r10 * px + r11 * py + r12 * pz)],
                [r20, r21, r22, pz - (r20 * px + r21 * py + r22 * pz)],
            ],
        }
    }

    #[inline]
    fn mul_point(&self, p: [f32; 3]) -> [f32; 3] {
        let m = &self.m;
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
        ]
    }

    #[inline]
    fn mul_dir(&self, d: [f32; 3]) -> [f32; 3] {
        let m = &self.m;
        [
            m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
            m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
            m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
        ]
    }
}

struct Scratch {
    bone_mats: Vec<Mat34>,
    bone_scales: Vec<f32>,
    anim_pos: Vec<[f32; 3]>,
    anim_norm: Vec<[f32; 3]>,
    ss_w: usize,
    ss_h: usize,
    zbuf: Vec<f32>,
    ss_rgba: Vec<[u8; 4]>,
}

pub struct Scene3D {
    verts: Vec<SkinnedVertex>,
    tris: Vec<TriIdx>,
    bones: Vec<Bone>,
    textures: Vec<Texture>,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    center: [f32; 3],
    min_y: f32,
    radius: f32,
    flip_v: bool,
    yaw_offset: f32,
    form: FormMode,
    scratch: Scratch,
}

fn load_png_texture(path: &Path) -> Option<Texture> {
    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width as usize;
    let h = info.height as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(w * h * 4);
            for c in raw.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(w * h * 4);
            for c in raw.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(w * h * 4);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    Some(Texture { w, h, rgba })
}

fn collect_pngs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_pngs(&p, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("png"))
            .unwrap_or(false)
        {
            out.push(p);
        }
    }
}

fn match_material_png(mat_name: &str, pngs: &[PathBuf]) -> Option<PathBuf> {
    let m = mat_name.to_ascii_lowercase();
    let score = |p: &Path| -> i32 {
        let fname = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if fname.contains("_ctrl") || fname.contains("_shad") || fname.contains("_eyehi") {
            return -100;
        }
        let mut s = 0;
        if m.contains("eye") {
            if fname.contains("_eye0.") || fname.ends_with("eye0.png") {
                s += 100;
            } else if fname.contains("eye") && !fname.contains("_all") {
                s += 50;
            }
        } else if m.contains("face") {
            if fname.contains("face_diff") {
                s += 100;
            } else if fname.contains("face") && !fname.contains("_base") {
                s += 60;
            }
        } else if m.contains("hair") {
            if fname.contains("hair_diff") {
                s += 100;
            } else if fname.contains("hair") && !fname.contains("_base") {
                s += 60;
            }
        } else if m.contains("tail") {
            if fname.contains("tail") && fname.contains("_diff") {
                s += 100;
            } else if fname.contains("tail") {
                s += 60;
            }
        } else if m.contains("bdy") || m.contains("body") {
            if fname.contains("bdy") && fname.contains("_diff") {
                s += 100;
            } else if fname.contains("bdy") && !fname.contains("_base") {
                s += 60;
            }
        } else if fname.contains("_diff") {
            s += 20;
        }
        s
    };

    pngs.iter()
        .map(|p| (score(p), p))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, p)| p.clone())
}

fn find_shadow_png(diff_path: &Path) -> Option<PathBuf> {
    let fname = diff_path.file_name()?.to_str()?;
    let lower = fname.to_ascii_lowercase();
    if let Some(pos) = lower.find("_diff") {
        let cand_name = format!("{}_shad_c{}", &fname[..pos], &fname[pos + 5..]);
        let cand = diff_path.with_file_name(cand_name);
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn strip_sketchfab_suffix(s: &str) -> &str {
    // Sketchfab glTF exporter appends "_049" / "_0175" to bone names (e.g. "Arm_L_099" -> "Arm_L")
    if let Some((head, tail)) = s.rsplit_once('_') {
        if tail.starts_with('0') && tail.len() >= 2 && tail.bytes().all(|b| b.is_ascii_digit()) {
            // Keep "_00", "_01", "_02", "_03" chain indices if head doesn't already end with a chain index
            let head_has_num = head
                .rsplit_once('_')
                .map(|(_, t)| t.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false);
            if tail.len() >= 3 || !head.contains("sp_") || head_has_num {
                return head;
            }
        }
    }
    s
}

fn classify_bone(name: &str) -> BoneRole {
    let raw = name.to_ascii_lowercase();
    let n = strip_sketchfab_suffix(&raw).to_string();
    if n.contains("handle")
        || n.ends_with("_end")
        || n.contains("ik")
        || n.contains("pole")
        || n.contains("target")
        || n.contains("locator")
    {
        return BoneRole::None;
    }
    let last_digit = n
        .chars()
        .rev()
        .find(|c| c.is_ascii_digit())
        .and_then(|c| c.to_digit(10))
        .unwrap_or(0) as u8;

    match n.as_str() {
        "hip" | "hips" => BoneRole::Hip,
        "waist" => BoneRole::Waist,
        "spine" => BoneRole::Spine,
        "chest" => BoneRole::Chest,
        "neck" => BoneRole::Neck,
        "head" => BoneRole::Head,
        "shoulder_l" => BoneRole::ShoulderL,
        "shoulder_r" => BoneRole::ShoulderR,
        "arm_l" => BoneRole::ArmL,
        "arm_r" => BoneRole::ArmR,
        "elbow_l" => BoneRole::ElbowL,
        "elbow_r" => BoneRole::ElbowR,
        "wrist_l" => BoneRole::WristL,
        "wrist_r" => BoneRole::WristR,
        "thigh_l" => BoneRole::ThighL,
        "thigh_r" => BoneRole::ThighR,
        "ankle_l" => BoneRole::AnkleL,
        "ankle_r" => BoneRole::AnkleR,
        "cheek_l" => BoneRole::CheekL,
        "cheek_r" => BoneRole::CheekR,
        "chin" => BoneRole::Chin,
        _ => {
            if n.contains("sleeve_l") {
                BoneRole::SleeveL
            } else if n.contains("sleeve_r") {
                BoneRole::SleeveR
            } else if (n.starts_with("ear_") || n.contains("sp_he_ear")) && n.contains("_l") {
                BoneRole::EarL(last_digit)
            } else if (n.starts_with("ear_") || n.contains("sp_he_ear")) && n.contains("_r") {
                BoneRole::EarR(last_digit)
            } else if n.contains("tail") {
                BoneRole::Tail(last_digit)
            } else if n.contains("ribbon") && n.contains("_l") {
                BoneRole::RibbonL(last_digit)
            } else if n.contains("ribbon") && n.contains("_r") {
                BoneRole::RibbonR(last_digit)
            } else if n.contains("hair0") {
                BoneRole::HairBangs
            } else if n.contains("hair2") && n.contains("_l") {
                BoneRole::HairSideL(last_digit)
            } else if n.contains("hair2") && n.contains("_r") {
                BoneRole::HairSideR(last_digit)
            } else if n.contains("hair4") {
                BoneRole::HairBack(last_digit)
            } else if n.contains("mskirt") {
                BoneRole::Skirt(last_digit)
            } else if n.contains("mantle") {
                BoneRole::Mantle(last_digit)
            } else if (n.starts_with("eye_") || n.starts_with("eyelash")) && n.ends_with("_l") {
                BoneRole::EyeL
            } else if (n.starts_with("eye_") || n.starts_with("eyelash")) && n.ends_with("_r") {
                BoneRole::EyeR
            } else {
                BoneRole::None
            }
        }
    }
}

fn mat4_mul_point(m: &ufbx::Matrix, p: ufbx::Vec3) -> [f32; 3] {
    [
        (m.m00 * p.x + m.m01 * p.y + m.m02 * p.z + m.m03) as f32,
        (m.m10 * p.x + m.m11 * p.y + m.m12 * p.z + m.m13) as f32,
        (m.m20 * p.x + m.m21 * p.y + m.m22 * p.z + m.m23) as f32,
    ]
}

fn mat4_mul_dir(m: &ufbx::Matrix, d: ufbx::Vec3) -> [f32; 3] {
    let x = (m.m00 * d.x + m.m01 * d.y + m.m02 * d.z) as f32;
    let y = (m.m10 * d.x + m.m11 * d.y + m.m12 * d.z) as f32;
    let z = (m.m20 * d.x + m.m21 * d.y + m.m22 * d.z) as f32;
    let len = (x * x + y * y + z * z).sqrt().max(1e-6);
    [x / len, y / len, z / len]
}

impl Scene3D {
    pub fn load(path: &Path, form: FormMode) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "fbx" => Self::load_fbx(path, form),
            "glb" | "gltf" | "vrm" => Self::load_gltf(path, form),
            _ => Err(WinCtlError::invalid(format!(
                "unsupported 3D format '.{ext}'; expected .fbx, .glb, .gltf, or .vrm"
            ))),
        }
    }

    fn load_fbx(path: &Path, form: FormMode) -> Result<Self> {
        let opts = ufbx::LoadOpts {
            target_axes: ufbx::CoordinateAxes::right_handed_y_up(),
            target_unit_meters: 1.0,
            ..Default::default()
        };
        let scene = ufbx::load_file(path.to_str().unwrap_or(""), opts)
            .map_err(|e| WinCtlError::invalid(format!("ufbx load failed: {}", e.description)))?;

        // Build topological bone table from scene.nodes (ufbx orders nodes parent-before-child)
        let mut node_id_to_bone: HashMap<u32, usize> = HashMap::new();
        let mut bones: Vec<Bone> = Vec::with_capacity(scene.nodes.len());
        for node in &scene.nodes {
            let parent = node
                .parent
                .as_ref()
                .and_then(|p| node_id_to_bone.get(&p.element.element_id).copied())
                .map(|i| i as i32)
                .unwrap_or(-1);
            let m = &node.node_to_world;
            let pivot = [m.m03 as f32, m.m13 as f32, m.m23 as f32];
            let role = classify_bone(node.element.name.as_ref());
            let b_idx = bones.len();
            bones.push(Bone {
                parent,
                pivot,
                role,
                side_sign: if pivot[0] >= 0.0 { 1.0 } else { -1.0 },
            });
            node_id_to_bone.insert(node.element.element_id, b_idx);
        }

        // Discover sibling PNG textures
        let mut pngs = Vec::new();
        if let Some(parent) = path.parent() {
            collect_pngs(parent, &mut pngs);
        }

        let mut textures: Vec<Texture> = vec![Texture {
            w: 1,
            h: 1,
            rgba: vec![235, 235, 240, 255],
        }];
        let mut tex_cache: HashMap<PathBuf, usize> = HashMap::new();

        let load_or_get = |tp: &PathBuf,
                           textures: &mut Vec<Texture>,
                           tex_cache: &mut HashMap<PathBuf, usize>|
         -> Option<usize> {
            if let Some(&idx) = tex_cache.get(tp) {
                return Some(idx);
            }
            if let Some(tex) = load_png_texture(tp) {
                let idx = textures.len();
                textures.push(tex);
                tex_cache.insert(tp.clone(), idx);
                return Some(idx);
            }
            None
        };

        let mut verts: Vec<SkinnedVertex> = Vec::new();
        let mut tris: Vec<TriIdx> = Vec::new();
        let mut tri_buf = vec![0u32; 64];

        for node in &scene.nodes {
            let Some(mesh) = node.mesh.as_ref() else {
                continue;
            };
            let nname = node.element.name.to_ascii_lowercase();
            if nname.contains("outline") || nname.contains("shadow") || nname.contains("collider") {
                continue;
            }
            let xform = &node.geometry_to_world;

            // Precompute per-control-point skin weights (up to 4 strongest influences)
            let mut cp_bones: Vec<[u16; 4]> = vec![[0; 4]; mesh.num_vertices];
            let mut cp_weights: Vec<[f32; 4]> = vec![[0.0; 4]; mesh.num_vertices];
            if let Some(skin) = mesh.skin_deformers.first() {
                let cluster_to_bone: Vec<Option<u16>> = skin
                    .clusters
                    .iter()
                    .map(|c| {
                        c.bone_node
                            .as_ref()
                            .and_then(|bn| node_id_to_bone.get(&bn.element.element_id).copied())
                            .map(|idx| idx as u16)
                    })
                    .collect();

                for (vi, sv) in skin.vertices.iter().enumerate() {
                    if vi >= mesh.num_vertices {
                        break;
                    }
                    let start = sv.weight_begin as usize;
                    let end = (start + sv.num_weights as usize).min(skin.weights.len());
                    let mut top = [(0u16, 0.0f32); 4];
                    for wi in start..end {
                        let sw = &skin.weights[wi];
                        let w = sw.weight as f32;
                        if w <= 1e-5 {
                            continue;
                        }
                        let Some(Some(b_idx)) = cluster_to_bone.get(sw.cluster_index as usize) else {
                            continue;
                        };
                        // Insert into top 4
                        let mut min_slot = 0;
                        for s in 1..4 {
                            if top[s].1 < top[min_slot].1 {
                                min_slot = s;
                            }
                        }
                        if w > top[min_slot].1 {
                            top[min_slot] = (*b_idx, w);
                        }
                    }
                    let sum: f32 = top.iter().map(|t| t.1).sum();
                    if sum > 1e-5 {
                        let inv = 1.0 / sum;
                        for s in 0..4 {
                            cp_bones[vi][s] = top[s].0;
                            cp_weights[vi][s] = top[s].1 * inv;
                        }
                    }
                }
            }

            // Deduplicate mesh corners into unique SkinnedVertex entries within this mesh
            let mut corner_map: HashMap<(u32, u32, u32), u32> = HashMap::new();

            for (part_i, part) in mesh.material_parts.iter().enumerate() {
                let mat = node
                    .materials
                    .get(part_i)
                    .or_else(|| mesh.materials.get(part_i));
                let mat_name = mat.map(|m| m.element.name.as_ref()).unwrap_or("");
                let mat_l = mat_name.to_ascii_lowercase();
                if mat_l.contains("outline") || mat_l.contains("eyehi") {
                    continue;
                }
                let is_face_or_eye = mat_l.contains("face") || mat_l.contains("eye");

                let mut diff_tex = 0usize;
                let mut shad_tex: Option<usize> = None;
                let mut found_path: Option<PathBuf> = None;
                if let Some(m) = mat {
                    if let Some(ref t) = m.pbr.base_color.texture {
                        let p = PathBuf::from(t.filename.as_ref());
                        if p.exists() {
                            found_path = Some(p);
                        }
                    } else if let Some(ref t) = m.fbx.diffuse_color.texture {
                        let p = PathBuf::from(t.filename.as_ref());
                        if p.exists() {
                            found_path = Some(p);
                        }
                    }
                }
                if found_path.is_none() {
                    found_path = match_material_png(mat_name, &pngs);
                }
                if let Some(tp) = found_path {
                    if let Some(idx) = load_or_get(&tp, &mut textures, &mut tex_cache) {
                        diff_tex = idx;
                    }
                    if let Some(sp) = find_shadow_png(&tp) {
                        shad_tex = load_or_get(&sp, &mut textures, &mut tex_cache);
                    }
                }

                for &face_idx in &part.face_indices {
                    let face = mesh.faces[face_idx as usize];
                    let num_tris = face.num_indices.saturating_sub(2) as usize;
                    if num_tris == 0 {
                        continue;
                    }
                    if tri_buf.len() < num_tris * 3 {
                        tri_buf.resize(num_tris * 3, 0);
                    }
                    let count = ufbx::triangulate_face(&mut tri_buf, mesh, face) as usize;
                    for t in 0..count {
                        let mut tri_indices = [0u32; 3];
                        for k in 0usize..3 {
                            let corner = tri_buf[t * 3 + k] as usize;
                            let cp = mesh.vertex_indices[corner] as usize;
                            let n_key = if mesh.vertex_normal.exists {
                                mesh.vertex_normal.indices[corner]
                            } else {
                                0
                            };
                            let uv_key = if mesh.vertex_uv.exists {
                                mesh.vertex_uv.indices[corner]
                            } else {
                                0
                            };
                            let key = (cp as u32, n_key, uv_key);
                            let v_idx = if let Some(&existing) = corner_map.get(&key) {
                                existing
                            } else {
                                let p = mesh.vertex_position[corner];
                                let n = if mesh.vertex_normal.exists {
                                    mesh.vertex_normal[corner]
                                } else {
                                    ufbx::Vec3 { x: 0.0, y: 1.0, z: 0.0 }
                                };
                                let uv = if mesh.vertex_uv.exists {
                                    let u = mesh.vertex_uv[corner];
                                    [u.x as f32, u.y as f32]
                                } else {
                                    [0.0, 0.0]
                                };
                                let new_idx = verts.len() as u32;
                                verts.push(SkinnedVertex {
                                    pos: mat4_mul_point(xform, p),
                                    norm: mat4_mul_dir(xform, n),
                                    uv,
                                    bones: cp_bones.get(cp).copied().unwrap_or([0; 4]),
                                    weights: cp_weights.get(cp).copied().unwrap_or([0.0; 4]),
                                });
                                corner_map.insert(key, new_idx);
                                new_idx
                            };
                            tri_indices[k] = v_idx;
                        }
                        tris.push(TriIdx {
                            i: tri_indices,
                            diff_tex,
                            shad_tex,
                            base_color: [255, 255, 255, 255],
                            is_face_or_eye,
                            alpha_blend: false,
                            mul_blend: false,
                            unlit: false,
                        });
                    }
                }
            }
        }

        if tris.is_empty() {
            return Err(WinCtlError::invalid("FBX contained no renderable triangles"));
        }

        Ok(Self::finalize(verts, tris, bones, textures, true, form))
    }

    fn load_gltf(path: &Path, form: FormMode) -> Result<Self> {
        let (doc, buffers, images) = gltf::import(path)
            .map_err(|e| WinCtlError::invalid(format!("glTF import failed: {e}")))?;

        let mut textures = vec![Texture {
            w: 1,
            h: 1,
            rgba: vec![235, 235, 240, 255],
        }];
        for img in images {
            let rgba = match img.format {
                gltf::image::Format::R8G8B8A8 => img.pixels,
                gltf::image::Format::R8G8B8 => {
                    let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                    for c in img.pixels.chunks_exact(3) {
                        out.extend_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                    out
                }
                _ => continue,
            };
            textures.push(Texture {
                w: img.width as usize,
                h: img.height as usize,
                rgba,
            });
        }

        fn mat4_mul_col(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
            let mut r = [[0.0f32; 4]; 4];
            for c in 0..4 {
                for row in 0..4 {
                    r[c][row] = a[0][row] * b[c][0]
                        + a[1][row] * b[c][1]
                        + a[2][row] * b[c][2]
                        + a[3][row] * b[c][3];
                }
            }
            r
        }
        fn xform_pt(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
            [
                m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
                m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
                m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
            ]
        }
        fn xform_dir(m: &[[f32; 4]; 4], d: [f32; 3]) -> [f32; 3] {
            let x = m[0][0] * d[0] + m[1][0] * d[1] + m[2][0] * d[2];
            let y = m[0][1] * d[0] + m[1][1] * d[1] + m[2][1] * d[2];
            let z = m[0][2] * d[0] + m[1][2] * d[1] + m[2][2] * d[2];
            let l = (x * x + y * y + z * z).sqrt().max(1e-6);
            [x / l, y / l, z / l]
        }

        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];

        // Pass 1: Walk scene hierarchy to compute world matrices & topological bone table
        let num_nodes = doc.nodes().len();
        let mut node_worlds: Vec<[[f32; 4]; 4]> = vec![ident; num_nodes];
        let mut node_to_bone: HashMap<usize, usize> = HashMap::new();
        let mut bones: Vec<Bone> = Vec::with_capacity(num_nodes);

        fn collect_nodes(
            node: gltf::Node,
            parent_m: [[f32; 4]; 4],
            parent_bone: i32,
            node_worlds: &mut Vec<[[f32; 4]; 4]>,
            node_to_bone: &mut HashMap<usize, usize>,
            bones: &mut Vec<Bone>,
        ) {
            let world_m = mat4_mul_col(parent_m, node.transform().matrix());
            let ni = node.index();
            node_worlds[ni] = world_m;
            let pivot = [world_m[3][0], world_m[3][1], world_m[3][2]];
            let role = classify_bone(node.name().unwrap_or(""));
            let b_idx = bones.len();
            bones.push(Bone {
                parent: parent_bone,
                pivot,
                role,
                side_sign: if pivot[0] >= 0.0 { 1.0 } else { -1.0 },
            });
            node_to_bone.insert(ni, b_idx);
            for child in node.children() {
                collect_nodes(child, world_m, b_idx as i32, node_worlds, node_to_bone, bones);
            }
        }

        if let Some(scene) = doc.default_scene().or_else(|| doc.scenes().next()) {
            for root in scene.nodes() {
                collect_nodes(root, ident, -1, &mut node_worlds, &mut node_to_bone, &mut bones);
            }
        }

        // Pass 2: Extract all meshes, applying glTF skin bind matrices when present
        let mut verts = Vec::new();
        let mut tris = Vec::new();

        for node in doc.nodes() {
            let Some(mesh) = node.mesh() else {
                continue;
            };
            let world_m = node_worlds[node.index()];

            // Precompute skin bind-pose matrices (joint_world * inverse_bind_matrix)
            let mut skin_mats: Vec<[[f32; 4]; 4]> = Vec::new();
            let mut skin_bone_ids: Vec<u16> = Vec::new();
            if let Some(skin) = node.skin() {
                let joints: Vec<usize> = skin.joints().map(|j| j.index()).collect();
                let ibms: Vec<[[f32; 4]; 4]> = skin
                    .reader(|b| Some(&buffers[b.index()]))
                    .read_inverse_bind_matrices()
                    .map(|it| it.collect())
                    .unwrap_or_else(|| vec![ident; joints.len()]);
                for (ji, &node_i) in joints.iter().enumerate() {
                    let ibm = ibms.get(ji).copied().unwrap_or(ident);
                    skin_mats.push(mat4_mul_col(node_worlds[node_i], ibm));
                    let b_id = node_to_bone.get(&node_i).copied().unwrap_or(0) as u16;
                    skin_bone_ids.push(b_id);
                }
            }

            for prim in mesh.primitives() {
                let reader = prim.reader(|b| Some(&buffers[b.index()]));
                let Some(pos_it) = reader.read_positions() else {
                    continue;
                };
                let positions: Vec<[f32; 3]> = pos_it.collect();
                let normals: Vec<[f32; 3]> = reader
                    .read_normals()
                    .map(|it| it.collect())
                    .unwrap_or_else(|| vec![[0.0, 1.0, 0.0]; positions.len()]);
                let uvs: Vec<[f32; 2]> = reader
                    .read_tex_coords(0)
                    .map(|tc| tc.into_f32().collect())
                    .unwrap_or_else(|| vec![[0.0, 0.0]; positions.len()]);
                let indices: Vec<usize> = reader
                    .read_indices()
                    .map(|idx| idx.into_u32().map(|i| i as usize).collect())
                    .unwrap_or_else(|| (0..positions.len()).collect());

                let joints_0: Vec<[u16; 4]> = reader
                    .read_joints(0)
                    .map(|j| j.into_u16().collect())
                    .unwrap_or_default();
                let weights_0: Vec<[f32; 4]> = reader
                    .read_weights(0)
                    .map(|w| w.into_f32().collect())
                    .unwrap_or_default();

                let mat = prim.material();
                let mat_name = mat.name().unwrap_or("").to_ascii_lowercase();
                if mat_name.contains("outline") {
                    continue;
                }
                let is_face_or_eye = mat_name.contains("face")
                    || mat_name.contains("eye")
                    || mat_name.contains("cheek")
                    || mat_name.contains("mayu")
                    || mat_name.contains("mouth");
                let mul_blend = mat_name.contains("cheek");
                let alpha_blend = mul_blend
                    || matches!(mat.alpha_mode(), gltf::material::AlphaMode::Blend)
                    || mat_name.contains("mayu")
                    || mat_name.contains("mouth")
                    || mat_name.contains("eye");
                let unlit = is_face_or_eye || mat_name.starts_with("mtl_m");

                let pbr = mat.pbr_metallic_roughness();
                let diff_tex = pbr
                    .base_color_texture()
                    .map(|info| info.texture().source().index() + 1)
                    .filter(|&i| i < textures.len())
                    .unwrap_or(0);
                let cf = pbr.base_color_factor();
                let base_color = [
                    (cf[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (cf[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (cf[2].clamp(0.0, 1.0) * 255.0) as u8,
                    (cf[3].clamp(0.0, 1.0) * 255.0) as u8,
                ];

                let has_skin =
                    !skin_mats.is_empty() && joints_0.len() == positions.len() && weights_0.len() == positions.len();

                let base_v = verts.len() as u32;
                for i in 0..positions.len() {
                    if has_skin {
                        let js = joints_0[i];
                        let ws = weights_0[i];
                        let wsum: f32 = ws.iter().sum();
                        if wsum > 1e-5 {
                            let inv = 1.0 / wsum;
                            let mut px = 0.0f32;
                            let mut py = 0.0f32;
                            let mut pz = 0.0f32;
                            let mut nx = 0.0f32;
                            let mut ny = 0.0f32;
                            let mut nz = 0.0f32;
                            let mut b_ids = [0u16; 4];
                            let mut b_ws = [0.0f32; 4];
                            for slot in 0..4 {
                                let w = ws[slot] * inv;
                                if w <= 1e-5 {
                                    continue;
                                }
                                let j_idx = (js[slot] as usize).min(skin_mats.len() - 1);
                                let tp = xform_pt(&skin_mats[j_idx], positions[i]);
                                let tn = xform_dir(&skin_mats[j_idx], normals[i]);
                                px += tp[0] * w;
                                py += tp[1] * w;
                                pz += tp[2] * w;
                                nx += tn[0] * w;
                                ny += tn[1] * w;
                                nz += tn[2] * w;
                                b_ids[slot] = skin_bone_ids[j_idx];
                                b_ws[slot] = w;
                            }
                            let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                            verts.push(SkinnedVertex {
                                pos: [px, py, pz],
                                norm: [nx / nlen, ny / nlen, nz / nlen],
                                uv: uvs[i],
                                bones: b_ids,
                                weights: b_ws,
                            });
                            continue;
                        }
                    }
                    verts.push(SkinnedVertex {
                        pos: xform_pt(&world_m, positions[i]),
                        norm: xform_dir(&world_m, normals[i]),
                        uv: uvs[i],
                        bones: [0; 4],
                        weights: [0.0; 4],
                    });
                }
                for chunk in indices.chunks_exact(3) {
                    tris.push(TriIdx {
                        i: [
                            base_v + chunk[0] as u32,
                            base_v + chunk[1] as u32,
                            base_v + chunk[2] as u32,
                        ],
                        diff_tex,
                        shad_tex: None,
                        base_color,
                        is_face_or_eye,
                        alpha_blend,
                        mul_blend,
                        unlit,
                    });
                }
            }
        }

        // Render opaque triangles first, then alpha-blended face overlays (cheeks, eyebrows, eyes, mouth)
        tris.sort_by_key(|t| t.alpha_blend as u8);

        if tris.is_empty() {
            return Err(WinCtlError::invalid("glTF contained no triangles"));
        }

        Ok(Self::finalize(verts, tris, bones, textures, false, form))
    }

    pub fn set_form(&mut self, form: FormMode) {
        self.form = form;
        let h = (self.bounds_max[1] - self.bounds_min[1]).max(1e-4);
        let cx = (self.bounds_min[0] + self.bounds_max[0]) * 0.5;
        let cz = (self.bounds_min[2] + self.bounds_max[2]) * 0.5;
        match form {
            FormMode::Full => {
                self.center = [cx, self.bounds_min[1] + h * 0.50, cz];
                self.radius = h * 0.53;
            }
            FormMode::Chibi => {
                // Un-squished spherical chibi framing (generous headroom for tall beret + ears)
                self.center = [cx, self.bounds_min[1] + h * 0.49, cz];
                self.radius = h * 0.41;
            }
            FormMode::Bust => {
                self.center = [cx, self.bounds_min[1] + h * 0.77, cz];
                self.radius = h * 0.27;
            }
        }
    }

    fn finalize(
        verts: Vec<SkinnedVertex>,
        tris: Vec<TriIdx>,
        mut bones: Vec<Bone>,
        textures: Vec<Texture>,
        flip_v: bool,
        form: FormMode,
    ) -> Self {
        let mut min_p = [f32::INFINITY; 3];
        let mut max_p = [f32::NEG_INFINITY; 3];
        for v in &verts {
            for a in 0..3 {
                min_p[a] = min_p[a].min(v.pos[a]);
                max_p[a] = max_p[a].max(v.pos[a]);
            }
        }
        let cx = (min_p[0] + max_p[0]) * 0.5;
        for b in &mut bones {
            b.side_sign = if b.pivot[0] >= cx { 1.0 } else { -1.0 };
        }

        let n_verts = verts.len();
        let n_bones = bones.len();
        let mut s = Self {
            verts,
            tris,
            bones,
            textures,
            bounds_min: min_p,
            bounds_max: max_p,
            center: [0.0; 3],
            min_y: min_p[1],
            radius: 1.0,
            flip_v,
            yaw_offset: 0.0,
            form,
            scratch: Scratch {
                bone_mats: vec![Mat34::IDENTITY; n_bones],
                bone_scales: vec![1.0; n_bones],
                anim_pos: vec![[0.0; 3]; n_verts],
                anim_norm: vec![[0.0, 1.0, 0.0]; n_verts],
                ss_w: 0,
                ss_h: 0,
                zbuf: Vec::new(),
                ss_rgba: Vec::new(),
            },
        };
        s.set_form(form);
        s
    }

    fn update_skeleton(&mut self, t: f32) {
        if self.bones.is_empty() {
            for (i, v) in self.verts.iter().enumerate() {
                self.scratch.anim_pos[i] = v.pos;
                self.scratch.anim_norm[i] = v.norm;
            }
            return;
        }

        // Periodic cute ear twitch pulse (every ~4.5 seconds)
        let ear_cycle = (t * 0.65) % 3.2;
        let ear_twitch = if ear_cycle < 0.35 {
            (ear_cycle / 0.35 * std::f32::consts::PI * 2.0).sin() * 0.22
        } else {
            0.0
        };
        let breath = (t * 1.8).sin();
        let sway = (t * 0.9).sin();
        let tail_wave = (t * 3.4).sin();

        let chibi = self.form == FormMode::Chibi;
        let feet_pivot = [
            (self.bounds_min[0] + self.bounds_max[0]) * 0.5,
            self.min_y,
            (self.bounds_min[2] + self.bounds_max[2]) * 0.5,
        ];

        for i in 0..self.bones.len() {
            let b = self.bones[i];
            let s = b.side_sign; // +1 for +X side, -1 for -X side

            let (rx, ry, rz) = match b.role {
                BoneRole::None
                | BoneRole::Hip
                | BoneRole::EyeL
                | BoneRole::EyeR
                | BoneRole::CheekL
                | BoneRole::CheekR
                | BoneRole::Chin
                | BoneRole::AnkleL
                | BoneRole::AnkleR
                | BoneRole::Skirt(_) => (0.0, 0.0, 0.0),
                BoneRole::Waist => (0.0, sway * 0.04, sway * 0.02),
                BoneRole::Spine => (breath * 0.02, sway * 0.03, sway * 0.015),
                BoneRole::Chest => (breath * 0.03, 0.0, -sway * 0.015),
                BoneRole::Neck => (-breath * 0.02, sway * 0.05, -sway * 0.03),
                BoneRole::Head => {
                    let boost = if chibi { 1.15 } else { 1.0 };
                    (
                        -0.02 + (t * 1.1).sin() * 0.025 * boost,
                        (t * 0.7).sin() * 0.09 * boost,
                        (t * 0.55).sin() * 0.05 * boost,
                    )
                }
                // Relax shoulders down naturally
                BoneRole::ShoulderL | BoneRole::ShoulderR => (0.0, 0.0, -s * 0.10),
                // In Chibi mode: cute outward mini A-pose; in Full mode: relaxed arms at sides
                BoneRole::ArmL | BoneRole::ArmR => {
                    let arm_drop = if chibi { 0.56 } else { 1.06 } + breath * 0.03;
                    let arm_fwd = if chibi { 0.04 } else { 0.14 } + sway * 0.03;
                    (0.02, -s * arm_fwd, -s * arm_drop)
                }
                // Soft natural elbow bend
                BoneRole::ElbowL | BoneRole::ElbowR => {
                    let bend = if chibi { 0.12 } else { 0.44 } + (t * 1.4).sin() * 0.03;
                    (0.03, -s * bend, -s * (if chibi { 0.02 } else { 0.10 }))
                }
                BoneRole::WristL | BoneRole::WristR => (0.0, -s * 0.08, s * 0.12),
                BoneRole::SleeveL | BoneRole::SleeveR => (0.0, 0.0, s * (0.06 + sway * 0.03)),
                // Cute Uma Musume ear flicks
                BoneRole::EarL(k) => {
                    let f = 1.0 + k as f32 * 0.18;
                    (ear_twitch * 0.6 * f, 0.0, -s * (ear_twitch * f + breath * 0.03))
                }
                BoneRole::EarR(k) => {
                    let f = 1.0 + k as f32 * 0.18;
                    (
                        ear_twitch * 0.25 * f,
                        0.0,
                        -s * (ear_twitch * 0.35 * f + breath * 0.03),
                    )
                }
                // Happy wagging horse tail
                BoneRole::Tail(k) => {
                    let phase = t * 3.4 - k as f32 * 0.45;
                    let amp = 0.12 + k as f32 * 0.03;
                    (0.05 + (t * 1.7).sin() * 0.03, phase.sin() * amp, phase.cos() * amp * 0.4)
                }
                // Gentle breeze in ribbons, hair, and cape/mantle
                BoneRole::RibbonL(k) | BoneRole::RibbonR(k) => {
                    let p = t * 1.9 - k as f32 * 0.4;
                    (0.04 + p.sin() * 0.05, 0.0, p.cos() * 0.06)
                }
                BoneRole::HairBangs => (0.0, 0.0, 0.0),
                BoneRole::HairSideL(k) | BoneRole::HairSideR(k) => {
                    let p = t * 1.5 - k as f32 * 0.35;
                    (0.02 + p.sin() * 0.03, 0.0, p.cos() * 0.025)
                }
                BoneRole::HairBack(k) => {
                    let p = t * 1.3 - k as f32 * 0.35;
                    (0.02 + p.sin() * 0.025, 0.0, p.cos() * 0.02)
                }
                BoneRole::Mantle(k) => {
                    let p = t * 1.4 - k as f32 * 0.35;
                    (0.03 + p.sin() * 0.035, 0.0, tail_wave * 0.015)
                }
                BoneRole::ThighL | BoneRole::ThighR => (0.0, 0.0, s * (if chibi { 0.015 } else { 0.035 })),
            };

            let mut local = if rx == 0.0 && ry == 0.0 && rz == 0.0 {
                Mat34::IDENTITY
            } else {
                Mat34::from_euler_pivot(b.pivot, rx, ry, rz)
            };

            // Strictly 1:1:1 UNIFORM scaling everywhere in Chibi mode -> ZERO squish/stretch anywhere!
            let parent_u = if b.parent >= 0 {
                self.scratch.bone_scales[b.parent as usize]
            } else {
                1.0
            };
            let mut local_u = 1.0f32;
            if chibi {
                match b.role {
                    BoneRole::Hip => {
                        local_u = 0.64;
                        let sc = Mat34::from_uniform_scale_pivot(feet_pivot, local_u);
                        local = sc.mul(&local);
                    }
                    BoneRole::Waist if (parent_u - 1.0).abs() < 1e-4 => {
                        local_u = 0.64;
                        let sc = Mat34::from_uniform_scale_pivot(feet_pivot, local_u);
                        local = sc.mul(&local);
                    }
                    BoneRole::ThighL | BoneRole::ThighR => {
                        local_u = 0.82;
                        let sc = Mat34::from_uniform_scale_pivot(b.pivot, local_u);
                        local = local.mul(&sc);
                    }
                    BoneRole::Head => {
                        // Exact 1:1:1 original head ratio at 1.48 / 0.64 = 2.31x chibi head-to-body ratio!
                        local_u = 1.48 / parent_u;
                        let sc = Mat34::from_uniform_scale_pivot(b.pivot, local_u);
                        local = local.mul(&sc);
                    }
                    BoneRole::HairSideL(0) | BoneRole::HairSideR(0) | BoneRole::HairBack(0) => {
                        local_u = 0.78;
                        let sc = Mat34::from_uniform_scale_pivot(b.pivot, local_u);
                        local = local.mul(&sc);
                    }
                    BoneRole::Tail(0) => {
                        local_u = 0.74;
                        let sc = Mat34::from_uniform_scale_pivot(b.pivot, local_u);
                        local = local.mul(&sc);
                    }
                    BoneRole::RibbonL(0) | BoneRole::RibbonR(0) => {
                        local_u = 0.68;
                        let sc = Mat34::from_uniform_scale_pivot(b.pivot, local_u);
                        local = local.mul(&sc);
                    }
                    _ => {}
                }
            }
            self.scratch.bone_scales[i] = parent_u * local_u;

            self.scratch.bone_mats[i] = if b.parent >= 0 {
                self.scratch.bone_mats[b.parent as usize].mul(&local)
            } else {
                local
            };
        }

        // Skin all unique vertices once
        for (i, v) in self.verts.iter().enumerate() {
            let w0 = v.weights[0];
            if w0 <= 1e-5 {
                self.scratch.anim_pos[i] = v.pos;
                self.scratch.anim_norm[i] = v.norm;
                continue;
            }
            let mut px = 0.0f32;
            let mut py = 0.0f32;
            let mut pz = 0.0f32;
            let mut nx = 0.0f32;
            let mut ny = 0.0f32;
            let mut nz = 0.0f32;
            for slot in 0..4 {
                let w = v.weights[slot];
                if w <= 1e-5 {
                    break;
                }
                let m = &self.scratch.bone_mats[v.bones[slot] as usize];
                let tp = m.mul_point(v.pos);
                let tn = m.mul_dir(v.norm);
                px += tp[0] * w;
                py += tp[1] * w;
                pz += tp[2] * w;
                nx += tn[0] * w;
                ny += tn[1] * w;
                nz += tn[2] * w;
            }
            let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
            self.scratch.anim_pos[i] = [px, py, pz];
            self.scratch.anim_norm[i] = [nx / nlen, ny / nlen, nz / nlen];
        }
    }

    pub fn render_frame(&mut self, bgra: &mut [u32], w: usize, h: usize, tick: i32, spin_mode: i32) {
        let t = tick as f32 * 0.033;
        self.update_skeleton(t);

        let ss_w = w * 2;
        let ss_h = h * 2;
        let ss_len = ss_w * ss_h;
        if self.scratch.ss_w != ss_w || self.scratch.ss_h != ss_h {
            self.scratch.ss_w = ss_w;
            self.scratch.ss_h = ss_h;
            self.scratch.zbuf = vec![f32::INFINITY; ss_len];
            self.scratch.ss_rgba = vec![[0u8; 4]; ss_len];
        } else {
            self.scratch.zbuf.fill(f32::INFINITY);
            self.scratch.ss_rgba.fill([0u8; 4]);
        }

        let sway_amp = if self.form == FormMode::Chibi { 0.14 } else { 0.24 };
        let yaw = match spin_mode % 3 {
            0 => self.yaw_offset + (t * 0.65).sin() * sway_amp, // gentle lively idle sway
            1 => self.yaw_offset + t * 1.05,                    // 360 turntable spin
            _ => self.yaw_offset,                               // steady front
        };
        let bob_amp = if self.form == FormMode::Chibi { 0.020 } else { 0.012 };
        let bob = (t * (if self.form == FormMode::Chibi { 2.5 } else { 1.8 })).sin()
            * (self.radius * bob_amp);
        let pitch: f32 = match self.form {
            FormMode::Bust => -0.02,
            FormMode::Chibi => 0.03, // eye-level slight upward portrait angle -> round chin & soft cheeks
            FormMode::Full => -0.05,
        };

        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();

        // Telephoto portrait projection in Chibi mode removes wide-angle nose/forehead foreshortening
        let (cam_dist, fov_scale) = if self.form == FormMode::Chibi {
            (self.radius * 5.2, (ss_h as f32) * 2.28)
        } else {
            (self.radius * 3.15, (ss_h as f32) * 1.38)
        };
        let half_w = ss_w as f32 * 0.5;
        let half_h = ss_h as f32
            * match self.form {
                FormMode::Bust => 0.54,
                FormMode::Chibi => 0.52,
                FormMode::Full => 0.50,
            };

        // Warm key light slightly front-top-right
        let lx = 0.28f32;
        let ly = 0.48f32;
        let lz = 0.83f32;

        // Soft ground shadow ellipse in full-body & chibi modes (tracks actual animated lowest boot Y!)
        if self.form != FormMode::Bust {
            let mut anim_min_y = f32::INFINITY;
            for p in &self.scratch.anim_pos {
                if p[1] < anim_min_y {
                    anim_min_y = p[1];
                }
            }
            let fy = (if anim_min_y.is_finite() { anim_min_y } else { self.min_y }) - self.center[1];
            let ry = fy * cp;
            let rz = fy * sp;
            let depth = cam_dist - rz;
            if depth > 0.1 {
                let foot_y = (half_h - ry * fov_scale / depth) as i32;
                let sh_rx = (ss_w as f32 * 0.17) as i32;
                let sh_ry = (ss_h as f32 * 0.022).max(5.0) as i32;
                let cx_i = half_w as i32;
                for dy in -sh_ry..=sh_ry {
                    let y = foot_y + dy;
                    if y < 0 || y >= ss_h as i32 {
                        continue;
                    }
                    let ny = dy as f32 / sh_ry as f32;
                    for dx in -sh_rx..=sh_rx {
                        let x = cx_i + dx;
                        if x < 0 || x >= ss_w as i32 {
                            continue;
                        }
                        let nx = dx as f32 / sh_rx as f32;
                        let d2 = nx * nx + ny * ny;
                        if d2 < 1.0 {
                            let a = ((1.0 - d2) * (1.0 - d2) * 95.0) as u8;
                            self.scratch.ss_rgba[y as usize * ss_w + x as usize] = [10, 12, 22, a];
                        }
                    }
                }
            }
        }

        let anim_pos = &self.scratch.anim_pos;
        let anim_norm = &self.scratch.anim_norm;
        let zbuf = &mut self.scratch.zbuf;
        let ss_rgba = &mut self.scratch.ss_rgba;

        for tri in &self.tris {
            let mut sx = [0.0f32; 3];
            let mut sy_arr = [0.0f32; 3];
            let mut inv_z = [0.0f32; 3];
            let mut ndotl_arr = [0.0f32; 3];
            let mut rim_arr = [0.0f32; 3];
            let mut uv = [[0.0f32; 2]; 3];

            let mut behind = false;
            for k in 0..3 {
                let vi = tri.i[k] as usize;
                let p = anim_pos[vi];
                let px = p[0] - self.center[0];
                let py = p[1] - self.center[1] + bob;
                let pz = p[2] - self.center[2];

                let rx = px * cy + pz * sy;
                let rz0 = -px * sy + pz * cy;
                let ry = py * cp - rz0 * sp;
                let rz = py * sp + rz0 * cp;

                let depth = cam_dist - rz;
                if depth <= 0.05 {
                    behind = true;
                    break;
                }
                let iz = 1.0 / depth;
                sx[k] = half_w + rx * fov_scale * iz;
                sy_arr[k] = half_h - ry * fov_scale * iz;
                inv_z[k] = iz;

                let n = anim_norm[vi];
                let nx = n[0] * cy + n[2] * sy;
                let nz0 = -n[0] * sy + n[2] * cy;
                let ny = n[1] * cp - nz0 * sp;
                let nz = n[1] * sp + nz0 * cp;

                ndotl_arr[k] = nx * lx + ny * ly + nz * lz;
                let fresnel = (1.0 - nz.abs()).clamp(0.0, 1.0);
                rim_arr[k] = fresnel * fresnel * fresnel * 24.0;

                let raw_uv = self.verts[vi].uv;
                let u = raw_uv[0];
                let v = if self.flip_v { 1.0 - raw_uv[1] } else { raw_uv[1] };
                uv[k] = [u * iz, v * iz];
            }
            if behind {
                continue;
            }

            let area = (sx[1] - sx[0]) * (sy_arr[2] - sy_arr[0])
                - (sy_arr[1] - sy_arr[0]) * (sx[2] - sx[0]);
            if area.abs() < 1e-4 {
                continue;
            }
            let inv_area = 1.0 / area;

            let min_x = sx[0].min(sx[1]).min(sx[2]).floor().max(0.0) as usize;
            let max_x = sx[0].max(sx[1]).max(sx[2]).ceil().min((ss_w - 1) as f32) as usize;
            let min_y = sy_arr[0].min(sy_arr[1]).min(sy_arr[2]).floor().max(0.0) as usize;
            let max_y = sy_arr[0]
                .max(sy_arr[1])
                .max(sy_arr[2])
                .ceil()
                .min((ss_h - 1) as f32) as usize;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let diff_tex = &self.textures[tri.diff_tex];
            let shad_tex = tri.shad_tex.map(|idx| &self.textures[idx]);
            let bc = [
                tri.base_color[0] as f32 / 255.0,
                tri.base_color[1] as f32 / 255.0,
                tri.base_color[2] as f32 / 255.0,
                tri.base_color[3] as f32 / 255.0,
            ];

            for y in min_y..=max_y {
                let py = y as f32 + 0.5;
                let row_off = y * ss_w;
                for x in min_x..=max_x {
                    let px = x as f32 + 0.5;
                    let w0 = ((sx[1] - px) * (sy_arr[2] - py) - (sy_arr[1] - py) * (sx[2] - px))
                        * inv_area;
                    if w0 < 0.0 {
                        continue;
                    }
                    let w1 = ((sx[2] - px) * (sy_arr[0] - py) - (sy_arr[2] - py) * (sx[0] - px))
                        * inv_area;
                    if w1 < 0.0 {
                        continue;
                    }
                    let w2 = 1.0 - w0 - w1;
                    if w2 < 0.0 {
                        continue;
                    }

                    let iz = w0 * inv_z[0] + w1 * inv_z[1] + w2 * inv_z[2];
                    let z = 1.0 / iz;
                    let idx = row_off + x;
                    if z >= zbuf[idx] {
                        continue;
                    }

                    let u = (w0 * uv[0][0] + w1 * uv[1][0] + w2 * uv[2][0]) * z;
                    let v = (w0 * uv[0][1] + w1 * uv[1][1] + w2 * uv[2][1]) * z;
                    let d = diff_tex.sample_bilinear(u, v);
                    let a = d[3] * bc[3];
                    if tri.alpha_blend {
                        if a < 8.0 {
                            continue;
                        }
                    } else if a < 105.0 {
                        continue;
                    }

                    if tri.mul_blend {
                        // Multiplicative blush overlay (white=transparent, pink=soft rosy cheek tint!)
                        let dst = ss_rgba[idx];
                        if dst[3] > 0 {
                            let af = (a / 255.0).clamp(0.0, 1.0);
                            let mr = (dst[0] as f32 * (1.0 - af + af * (d[0] / 255.0))).clamp(0.0, 255.0) as u8;
                            let mg = (dst[1] as f32 * (1.0 - af + af * (d[1] / 255.0))).clamp(0.0, 255.0) as u8;
                            let mb = (dst[2] as f32 * (1.0 - af + af * (d[2] / 255.0))).clamp(0.0, 255.0) as u8;
                            ss_rgba[idx] = [mr, mg, mb, dst[3]];
                        }
                        continue;
                    }

                    if !tri.alpha_blend || a >= 235.0 {
                        zbuf[idx] = z;
                    }

                    let ndotl = w0 * ndotl_arr[0] + w1 * ndotl_arr[1] + w2 * ndotl_arr[2];
                    let rim = if tri.is_face_or_eye || tri.unlit {
                        0.0
                    } else {
                        w0 * rim_arr[0] + w1 * rim_arr[1] + w2 * rim_arr[2]
                    };

                    // Authentic Uma Musume anime cel-shading blend (diff <-> shad_c) or clean unlit mini look
                    let cel_t = if tri.is_face_or_eye {
                        ((ndotl + 0.35) / 0.28).clamp(0.0, 1.0)
                    } else {
                        ((ndotl + 0.06) / 0.18).clamp(0.0, 1.0)
                    };

                    let (mut r, mut g, mut b) = if tri.unlit {
                        (d[0], d[1], d[2])
                    } else if let Some(stex) = shad_tex {
                        let s = stex.sample_bilinear(u, v);
                        (
                            s[0] + (d[0] - s[0]) * cel_t,
                            s[1] + (d[1] - s[1]) * cel_t,
                            s[2] + (d[2] - s[2]) * cel_t,
                        )
                    } else {
                        let k = 0.82 + 0.18 * cel_t;
                        (d[0] * k, d[1] * k, d[2] * k)
                    };

                    r = (r * bc[0] + rim).clamp(0.0, 255.0);
                    g = (g * bc[1] + rim * 0.96).clamp(0.0, 255.0);
                    b = (b * bc[2] + rim * 1.05).clamp(0.0, 255.0);

                    if tri.alpha_blend && a < 250.0 {
                        let dst = ss_rgba[idx];
                        let af = a / 255.0;
                        let inv = 1.0 - af;
                        let nr = (r * af + dst[0] as f32 * inv).clamp(0.0, 255.0) as u8;
                        let ng = (g * af + dst[1] as f32 * inv).clamp(0.0, 255.0) as u8;
                        let nb = (b * af + dst[2] as f32 * inv).clamp(0.0, 255.0) as u8;
                        let na = (a + dst[3] as f32 * inv).clamp(0.0, 255.0) as u8;
                        ss_rgba[idx] = [nr, ng, nb, na];
                    } else {
                        ss_rgba[idx] = [r as u8, g as u8, b as u8, 255];
                    }
                }
            }
        }

        // 2x2 SSAA downsample -> premultiplied BGRA (perfect smooth alpha silhouette!)
        for y in 0..h {
            let y0 = (y * 2) * ss_w;
            let y1 = y0 + ss_w;
            let dst_row = y * w;
            for x in 0..w {
                let x0 = x * 2;
                let p00 = ss_rgba[y0 + x0];
                let p10 = ss_rgba[y0 + x0 + 1];
                let p01 = ss_rgba[y1 + x0];
                let p11 = ss_rgba[y1 + x0 + 1];

                let a_sum = p00[3] as u32 + p10[3] as u32 + p01[3] as u32 + p11[3] as u32;
                if a_sum == 0 {
                    bgra[dst_row + x] = 0;
                    continue;
                }
                // Premultiply each subpixel before averaging for exact AC_SRC_ALPHA compositing
                let r_sum = (p00[0] as u32 * p00[3] as u32
                    + p10[0] as u32 * p10[3] as u32
                    + p01[0] as u32 * p01[3] as u32
                    + p11[0] as u32 * p11[3] as u32)
                    / 255;
                let g_sum = (p00[1] as u32 * p00[3] as u32
                    + p10[1] as u32 * p10[3] as u32
                    + p01[1] as u32 * p01[3] as u32
                    + p11[1] as u32 * p11[3] as u32)
                    / 255;
                let b_sum = (p00[2] as u32 * p00[3] as u32
                    + p10[2] as u32 * p10[3] as u32
                    + p01[2] as u32 * p01[3] as u32
                    + p11[2] as u32 * p11[3] as u32)
                    / 255;

                let a = (a_sum + 2) >> 2;
                let r = ((r_sum + 2) >> 2).min(a);
                let g = ((g_sum + 2) >> 2).min(a);
                let b = ((b_sum + 2) >> 2).min(a);
                bgra[dst_row + x] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }
}

/* ---------- C11 Window Bridge ---------- */

type RenderCb = extern "C" fn(*mut u32, i32, i32, i32, i32, *mut c_void);
type ActionCb = extern "C" fn(i32, *mut c_void);
type ModelCb = extern "C" fn(i32, *const c_char, *mut c_void);

extern "C" {
    fn winctl_custom_indicator_run(
        width: i32,
        height: i32,
        label_utf8: *const c_char,
        pos_x: i32,
        pos_y: i32,
        duration_ms: u32,
        with_tray: i32,
        initial_form: i32,
        render_cb: RenderCb,
        render_ud: *mut c_void,
        action_cb: Option<ActionCb>,
        action_ud: *mut c_void,
    ) -> i32;

    fn winctl_indicator_set_model_hook(cb: Option<ModelCb>, ud: *mut c_void);
}

extern "C" fn scene_render_trampoline(
    px: *mut u32,
    w: i32,
    h: i32,
    tick: i32,
    spin_mode: i32,
    ud: *mut c_void,
) {
    if px.is_null() || ud.is_null() || w <= 0 || h <= 0 {
        return;
    }
    // Single-threaded Win32 UI timer callback owns exclusive access to Scene3D
    let scene = unsafe { &mut *(ud as *mut Scene3D) };
    let slice = unsafe { std::slice::from_raw_parts_mut(px, (w as usize) * (h as usize)) };
    scene.render_frame(slice, w as usize, h as usize, tick, spin_mode);
}

extern "C" fn scene_model_trampoline(form_mode: i32, path_utf8: *const c_char, ud: *mut c_void) {
    if ud.is_null() {
        return;
    }
    let scene = unsafe { &mut *(ud as *mut Scene3D) };
    let form = FormMode::from_i32(form_mode);
    if !path_utf8.is_null() {
        let p_str = unsafe { std::ffi::CStr::from_ptr(path_utf8).to_string_lossy().to_string() };
        if !p_str.trim().is_empty() {
            let p = Path::new(&p_str);
            match Scene3D::load(p, form) {
                Ok(new_scene) => {
                    *scene = new_scene;
                    let fname = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&p_str);
                    let _ = crate::overlay::show_hud(
                        "winctl · 3D model switched",
                        fname,
                        2200,
                        -1,
                        -1,
                    );
                }
                Err(e) => {
                    let _ = crate::overlay::show_hud(
                        "winctl · 3D load failed",
                        &e.message,
                        3500,
                        -1,
                        -1,
                    );
                }
            }
            return;
        }
    }
    scene.set_form(form);
}

struct ActionState {
    cb: Arc<Mutex<Box<dyn FnMut(i32) + Send>>>,
}

extern "C" fn action_trampoline(id: i32, ud: *mut c_void) {
    if ud.is_null() {
        return;
    }
    let st = unsafe { &*(ud as *const ActionState) };
    if let Ok(mut f) = st.cb.lock() {
        f(id);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_model3d_indicator<F>(
    model_path: &Path,
    width: i32,
    height: i32,
    form: FormMode,
    label: &str,
    x: i32,
    y: i32,
    duration_ms: u32,
    with_tray: bool,
    on_action: F,
) -> Result<()>
where
    F: FnMut(i32) + Send + 'static,
{
    init_dpi_awareness();
    crate::overlay::install_indicator_handler_hooks();
    let scene = Box::into_raw(Box::new(Scene3D::load(model_path, form)?));
    let act_st = Box::into_raw(Box::new(ActionState {
        cb: Arc::new(Mutex::new(Box::new(on_action))),
    }));
    let lbl = CString::new(label.replace('\0', " ")).unwrap_or_default();

    unsafe {
        winctl_indicator_set_model_hook(Some(scene_model_trampoline), scene as *mut c_void);
    }

    let ok = unsafe {
        winctl_custom_indicator_run(
            width,
            height,
            lbl.as_ptr(),
            x,
            y,
            duration_ms,
            if with_tray { 1 } else { 0 },
            form as i32,
            scene_render_trampoline,
            scene as *mut c_void,
            Some(action_trampoline),
            act_st as *mut c_void,
        )
    };

    unsafe {
        winctl_indicator_set_model_hook(None, std::ptr::null_mut());
        drop(Box::from_raw(scene));
        drop(Box::from_raw(act_st));
    }
    if ok == 0 {
        return Err(WinCtlError::win32("winctl_custom_indicator_run failed"));
    }
    Ok(())
}
