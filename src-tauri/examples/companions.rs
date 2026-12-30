//! Bake the supplied Bedrock resource pack into a transparent sprite sheet.
//! cargo run --example companions -- path/to/resource_pack
use serde_json::Value;
use std::{
    f64::consts::TAU,
    fs,
    io::{BufWriter, Cursor},
    path::Path,
};
type V = [f64; 3];
const N: usize = 128;
const COUNT: usize = 16;
fn json(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}
fn num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str()?.split_whitespace().next()?.parse().ok())
        .unwrap_or_default()
}
fn vec3(v: &Value) -> V {
    [num(&v[0]), num(&v[1]), num(&v[2])]
}
fn add(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] + b[i])
}
fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}
fn rotate(mut p: V, pivot: V, axis: usize, deg: f64) -> V {
    p = sub(p, pivot);
    let (s, c) = deg.to_radians().sin_cos();
    let (i, j) = ((axis + 1) % 3, (axis + 2) % 3);
    (p[i], p[j]) = (c * p[i] - s * p[j], s * p[i] + c * p[j]);
    add(p, pivot)
}
struct Model {
    kind: usize,
    moving: bool,
    reacting: bool,
    reward: u8,
    stride: Value,
    bones: Value,
    pose: Value,
    base: Value,
    tex: Vec<u8>,
    width: usize,
}
impl Model {
    fn load(root: &Path, kind: usize, variant: &str, moving: bool, reacting: bool) -> Self {
        let name = ["cat", "wolf", "parrot", "parrot"][kind];
        let geo = json(&root.join(format!("models/entity/{name}.geo.json")));
        let geo = &geo["minecraft:geometry"][0];
        let suffix = if kind == 1 { "s" } else { "" };
        let anim = json(&root.join(format!("animations/{name}.animation{suffix}.json")));
        let key = if moving {
            ["walk", "setup", "moving"][kind]
        } else {
            ["sit", "sitting", "dance", "sitting"][kind]
        };
        let stride = if kind == 1 {
            "animation.wolf.leg_default"
        } else {
            "animation.cat.walk"
        };
        let pose = anim["animations"][format!("animation.{name}.{key}")]["bones"].clone();
        assert!(pose.is_object());
        let entity = json(&root.join(format!("entity/{name}.entity.json")));
        let path = entity["minecraft:client_entity"]["description"]["textures"][variant]
            .as_str()
            .unwrap();
        let bytes = fs::read(
            root.join(path)
                .with_extension(if kind == 1 { "tga" } else { "png" }),
        )
        .unwrap();
        let width = geo["description"]["texture_width"].as_u64().unwrap() as usize;
        let tex = if kind == 1 {
            // Bottom-up BGRA. Alpha is the collar dye mask in the tame texture.
            assert_eq!(&bytes[16..18], &[32, 8]);
            let mut out = vec![];
            for row in bytes[18..18 + width * 32 * 4].chunks_exact(width * 4).rev() {
                for c in row.chunks_exact(4) {
                    out.extend_from_slice(&if c[3] > 127 {
                        [191, 37, 43, 254]
                    } else {
                        [c[2], c[1], c[0], 255]
                    });
                }
            }
            out
        } else {
            let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
            let mut out = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut out).unwrap();
            assert_eq!(info.color_type, png::ColorType::Rgba);
            out
        };
        Self {
            kind,
            moving,
            reacting,
            reward: 0,
            stride: anim["animations"][stride]["bones"].clone(),
            bones: geo["bones"].clone(),
            pose,
            base: anim["animations"]["animation.parrot.base"]["bones"].clone(),
            tex,
            width,
        }
    }
    // Only the pose channels required for the three companions. Convert Bedrock
    // pitch to Y-up, keeping the head level and the paws planted.
    fn pose(&self, b: &Value, mut p: V, t: f64) -> V {
        let name = b["name"].as_str().unwrap().to_lowercase();
        let n = name.as_str();
        let pivot = vec3(&b["pivot"]);
        let channel = &self.pose[n];
        let pos = vec3(&channel["position"]);
        let pitch = -num(&channel["rotation"][0]);
        if self.moving && self.kind < 2 {
            // Sample the supplied diagonal leg pairs at a moderate walking speed.
            let mut origin = pivot;
            if self.kind == 1 && n != "head" {
                origin = add(pos, [0., 24., 0.]);
            }
            let mut angle = pitch;
            if n.contains("leg") {
                let expr = self.stride[n]["rotation"][0]
                    .as_str()
                    .expect("walk channel");
                let amplitude = expr
                    .split(") * ")
                    .nth(1)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<f64>()
                    .unwrap();
                let sign = if expr.contains("+ 180") { -1. } else { 1. };
                angle = sign * t.cos() * amplitude * 0.42;
            } else if n == "body" || n == "upperbody" {
                angle = -90.;
            } else if n == "tail" {
                angle = -68. + t.sin() * 8.;
            } else if n == "tail1" {
                angle = -51.57;
            } else if n == "tail2" {
                origin = add([0., 9., 8.], rotate([0., -8., 0.], [0.; 3], 0, -51.57));
                angle = -65. + t.sin() * 13.;
            }
            if self.reacting && n == "head" {
                angle = 26. + 5. * t.cos();
            }
            let mut q = add(origin, rotate(sub(p, pivot), [0.; 3], 0, angle));
            if !n.contains("leg") {
                q[1] += 0.18 * (2. * t).cos();
            }
            return q;
        }
        match self.kind {
            0 => {
                let body = vec3(&self.bones[0]["pivot"]);
                let angle = -num(&self.pose["body"]["rotation"][0]);
                let anchor = rotate(add(pivot, pos), body, 0, angle);
                let rot = match n {
                    "head" if self.reacting => 26. + 6. * t.cos(),
                    "head" if self.reward == 2 => -14. * (1. - t.cos()),
                    "head" if self.reward == 1 => 8. + 6. * t.sin(),
                    "head" => 0.,
                    "body" => angle - 90.,
                    "tail1" | "tail2" => pitch,
                    _ => angle + pitch,
                };
                let mut point = add(rotate(sub(p, pivot), [0.; 3], 0, rot), anchor);
                if self.reward == 1 && n == "head" {
                    point = rotate(point, anchor, 2, 13. * t.sin());
                    point[1] += 0.23 * (3. * t).sin();
                }
                if n != "body" {
                    point = add(point, vec3(&self.pose["body"]["position"]));
                }
                if n.starts_with("tail") {
                    let root = add(rotate([0., 6., 9.], body, 0, angle), [0., -1., 0.]);
                    point = rotate(
                        sub(p, pivot),
                        [0.; 3],
                        0,
                        if n == "tail1" { -69. } else { -90. },
                    );
                    point = add(root, point);
                    if n == "tail2" {
                        point = add(point, [0., -2.86, 7.47]);
                    }
                    point = rotate(
                        point,
                        root,
                        1,
                        22. + t.sin() * if self.reacting { 16. } else { 6. },
                    );
                }
                point
            }
            1 => {
                if n == "head" {
                    if self.reacting {
                        return rotate(
                            rotate(p, pivot, 0, 22. + 5. * t.cos()),
                            pivot,
                            2,
                            10. * t.sin(),
                        );
                    }
                    if self.reward == 2 {
                        return rotate(p, pivot, 0, -15. * (1. - t.cos()));
                    }
                    if self.reward == 1 {
                        return rotate(p, pivot, 2, 11. * t.sin());
                    }
                    return rotate(p, pivot, 2, 3. * t.sin());
                }
                let anchor = add(pos, [0., 24., 0.]);
                let rot = if n == "tail" { -76. } else { pitch };
                let q = rotate(sub(p, pivot), [0.; 3], 0, rot);
                add(
                    anchor,
                    if n == "tail" {
                        rotate(
                            q,
                            [0.; 3],
                            1,
                            (if self.reward == 1 {
                                50.
                            } else if self.reacting {
                                34.
                            } else {
                                18.
                            }) * (2. * t).sin(),
                        )
                    } else {
                        q
                    },
                )
            }
            _ => {
                if self.moving {
                    if n.starts_with("wing") {
                        let sign = if n == "wing0" { 1. } else { -1. };
                        p = rotate(p, pivot, 0, 40.);
                        p = rotate(p, pivot, 1, -180.);
                        p = rotate(p, pivot, 2, sign * (70. + t.cos() * 57.3));
                    } else if n == "tail" {
                        p = rotate(p, pivot, 0, -72.);
                    } else if n.starts_with("leg") {
                        p = rotate(p, pivot, 0, -52.);
                    } else if n == "feather" {
                        p = rotate(p, [0., 10., -2.8], 0, 14.);
                    }
                    return rotate(p, [0., 6., -2.5], 0, -12.);
                }
                let dance = self.kind == 2;
                // entity/parrot.entity.json drives dance.x/y with cosine and negative sine.
                let offset = if dance {
                    [t.cos(), -t.sin(), 0.]
                } else {
                    vec3(&self.pose["body"]["position"])
                };
                if n.starts_with("leg") {
                    let roll = if dance {
                        num(&channel["rotation"][2])
                    } else {
                        0.
                    };
                    return rotate(
                        rotate(p, pivot, 0, if dance { 16.713 } else { -73.287 }),
                        pivot,
                        2,
                        roll,
                    );
                }
                if n.starts_with("wing") {
                    let base = &self.base[n]["rotation"];
                    p = rotate(p, pivot, 0, -num(&base[0]));
                    p = rotate(p, pivot, 1, num(&base[1]));
                    let flap = if self.reward == 1 {
                        (if n == "wing0" { 1. } else { -1. }) * 38. * (1. - t.cos())
                    } else {
                        0.
                    };
                    p = rotate(p, pivot, 2, num(&channel["rotation"][2]) + flap);
                } else if n == "tail" {
                    p = rotate(p, pivot, 0, pitch);
                } else if n == "head" || b["parent"] == "head" {
                    if n == "feather" {
                        p = rotate(p, [0., 10., -2.8], 0, 14.);
                    }
                    if self.reward == 2 {
                        p = rotate(p, [0., 8.3, -2.8], 0, -19. * (1. - t.cos()));
                    }
                    let roll = self.pose["head"]["rotation"][2]
                        .as_str()
                        .and_then(|s| {
                            s.split('*')
                                .nth(1)?
                                .split_whitespace()
                                .next()?
                                .parse::<f64>()
                                .ok()
                        })
                        .unwrap_or(0.);
                    p = rotate(p, [0., 8.3, -2.8], 2, offset[1] * roll);
                }
                add(p, offset)
            }
        }
    }
    fn frame(&self, t: f64) -> Vec<u8> {
        let mut buf = vec![0; N * N * 4];
        let mut depth = vec![f64::NEG_INFINITY; N * N];
        let (zoom, cx, cy, angle) = if self.moving {
            [
                (3.45, 78., 102., -66.),
                (3.9, 61., 98., 66.),
                (7., 62., 105., 40.),
            ][self.kind]
        } else {
            match self.kind {
                0 => (5.8, 61., 103., -32.),
                1 => (5.6, 60., 96., 32.),
                _ => (7., 59., 106., 30.),
            }
        };
        for b in self.bones.as_array().unwrap() {
            for cube in b["cubes"].as_array().unwrap() {
                let origin = vec3(&cube["origin"]);
                let size = vec3(&cube["size"]);
                let [w, h, d] = size;
                let [u, v, _] = vec3(&cube["uv"]);
                let screen = |bits: usize| {
                    let point = std::array::from_fn(|i| {
                        origin[i] + if bits & (1 << i) != 0 { size[i] } else { 0. }
                    });
                    let view = rotate(
                        rotate(self.pose(b, point, t), [0.; 3], 1, angle),
                        [0.; 3],
                        0,
                        -12.,
                    );
                    [cx + zoom * view[0], cy - zoom * view[1], -view[2]]
                };
                // Three projected corners define the UV basis for each box face.
                for (a, bx, c, tx, ty, tw, th, light) in [
                    (2, 3, 0, u + d, v + d, w, h, 1.),
                    (7, 6, 5, u + 2. * d + w, v + d, w, h, 0.79),
                    (6, 2, 4, u, v + d, d, h, 0.82),
                    (3, 7, 1, u + d + w, v + d, d, h, 0.82),
                    (6, 7, 2, u + d, v, w, d, 1.09),
                    (0, 1, 4, u + d + w, v, w, d, 0.64),
                ] {
                    let o = screen(a);
                    let x = sub(screen(bx), o);
                    let y = sub(screen(c), o);
                    let det = x[0] * y[1] - x[1] * y[0];
                    if det.abs() < 0.00001 {
                        continue;
                    }
                    let range = |i: usize| {
                        let start = o[i] + x[i].min(0.) + y[i].min(0.);
                        let end = o[i] + x[i].max(0.) + y[i].max(0.);
                        start.floor() as usize..(end.ceil() as usize).min(N)
                    };
                    for j in range(1) {
                        for i in range(0) {
                            let dx = i as f64 + 0.5 - o[0];
                            let dy = j as f64 + 0.5 - o[1];
                            let s = (dx * y[1] - dy * y[0]) / det;
                            let r = (dy * x[0] - dx * x[1]) / det;
                            if !(0.0..1.0).contains(&s) || !(0.0..1.0).contains(&r) {
                                continue;
                            }
                            let z = o[2] + s * x[2] + r * y[2];
                            let dst = j * N + i;
                            if z < depth[dst] {
                                continue;
                            }
                            let src =
                                ((ty + r * th) as usize * self.width + (tx + s * tw) as usize) * 4;
                            if self.tex[src + 3] == 0 {
                                continue;
                            }
                            depth[dst] = z;
                            for k in 0..3 {
                                buf[dst * 4 + k] = (self.tex[src + k] as f64 * light) as u8;
                            }
                            buf[dst * 4 + 3] = if self.kind == 1 {
                                self.tex[src + 3]
                            } else {
                                255
                            };
                        }
                    }
                }
            }
        }
        buf
    }
}
// Bake the pack's heart billboard and exponential drag into a transparent
// strip. Positions are projected into the space above a desktop pet.
fn hearts(root: &Path) {
    let effect = json(&root.join("particles/heart.json"));
    let effect = &effect["particle_effect"];
    let parts = &effect["components"];
    let uv = &parts["minecraft:particle_appearance_billboard"]["uv"];
    let path = effect["description"]["basic_render_parameters"]["texture"]
        .as_str()
        .unwrap();
    let bytes = fs::read(root.join(path).with_extension("png")).unwrap();
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    let mut tex = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut tex).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    let drag = num(&parts["minecraft:particle_motion_dynamic"]["linear_drag_coefficient"]);
    let speed = num(&parts["minecraft:particle_initial_speed"]);
    let mut out = vec![0u8; 32 * 96 * 80 * 4];
    for f in 0..32 {
        for (x, size, delay, life) in [
            (48, 23, 0., 1.32),
            (21, 19, 0.12, 0.68),
            (75, 17, 0.21, 0.91),
        ] {
            let t = f as f64 / 24. - delay;
            if t < 0. || t >= life {
                continue;
            }
            let y = 78 - size - (speed / drag * (1. - (-drag * t).exp()) * 94.).round() as usize;
            for j in 0..size {
                for i in 0..size {
                    let sx = num(&uv["uv"][0]) as usize + i * 8 / size;
                    let sy = num(&uv["uv"][1]) as usize + j * 8 / size;
                    let src = (sy * info.width as usize + sx) * 4;
                    let dst = ((y + j) * 32 * 96 + f * 96 + x - size / 2 + i) * 4;
                    out[dst..dst + 4].copy_from_slice(&tex[src..src + 4]);
                }
            }
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/hearts.png");
    let mut png = png::Encoder::new(BufWriter::new(fs::File::create(path).unwrap()), 32 * 96, 80);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(&out).unwrap();
}

fn main() {
    hearts(Path::new(&std::env::args_os().nth(1).unwrap()));
    bake(false, false, 1);
    bake(false, false, 2);
    if std::env::var_os("REWARDS_ONLY").is_some() {
        return;
    }
    bake(false, false, 0);
    bake(true, false, 0);
    bake(false, true, 0);
    bake(true, true, 0);
}
fn bake(moving: bool, reacting: bool, reward: u8) {
    let root = std::env::args_os().nth(1).expect("resource_pack path");
    let width = N * COUNT;
    let variants: Vec<Vec<Value>> =
        serde_json::from_str(include_str!("../../src/variants.json")).unwrap();
    let rows: Vec<_> = (0..if reacting {
        2
    } else if moving {
        3
    } else {
        4
    })
        .flat_map(|kind| {
            variants[kind.min(2)]
                .iter()
                .map(move |v| (kind, v["key"].as_str().unwrap()))
        })
        .collect();
    let mut pixels = vec![0; width * N * rows.len() * 4];
    for (row, &(kind, key)) in rows.iter().enumerate() {
        let kind = if reward != 0 && kind == 2 { 3 } else { kind };
        let mut model = Model::load(Path::new(&root), kind, key, moving, reacting);
        model.reward = reward;
        for f in 0..COUNT {
            let frame = model.frame(TAU * f as f64 / COUNT as f64);
            assert!(frame.chunks_exact(4).any(|p| p[3] > 0));
            assert!(
                frame.chunks_exact(4).enumerate().all(|(i, p)| p[3] == 0
                    || (i % N > 0 && i % N < N - 1 && i / N > 0 && i / N < N - 1)),
                "edge contact in {key}, frame {f}"
            );
            for y in 0..N {
                let i = ((row * N + y) * width + f * N) * 4;
                pixels[i..i + N * 4].copy_from_slice(&frame[y * N * 4..(y + 1) * N * 4]);
            }
        }
    }
    // Keep the source dye mask separate from the coat and its markings.
    let mut mask = Vec::with_capacity(pixels.len() / 2);
    for pixel in pixels.chunks_exact_mut(4) {
        let dye = pixel[3] == 254;
        mask.extend_from_slice(&[255, if dye { 255 } else { 0 }]);
        if dye {
            pixel[3] = 255;
        }
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
    let file = fs::File::create(dir.join(if reacting && moving {
        "chase-collars.png"
    } else if reward == 1 {
        "petting-collars.png"
    } else if reward == 2 {
        "eating-collars.png"
    } else if reacting {
        "watch-collars.png"
    } else if moving {
        "moving-collars.png"
    } else {
        "collars.png"
    }))
    .unwrap();
    let mut png = png::Encoder::new(BufWriter::new(file), width as u32, (rows.len() * N) as u32);
    png.set_color(png::ColorType::GrayscaleAlpha);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(&mask).unwrap();
    if let Some(path) = std::env::args_os().nth(2 + moving as usize + 2 * reacting as usize) {
        let mut sheet = vec![0; 5 * N * 6 * N * 4];
        for row in 0..rows.len() {
            for y in 0..N {
                let dest = ((row / 5 * N + y) * 5 * N + row % 5 * N) * 4;
                let src = ((row * N + y) * width + N * 3) * 4;
                sheet[dest..dest + N * 4].copy_from_slice(&pixels[src..src + N * 4]);
            }
        }
        let mut preview = png::Encoder::new(
            BufWriter::new(fs::File::create(path).unwrap()),
            (5 * N) as u32,
            (6 * N) as u32,
        );
        preview.set_color(png::ColorType::Rgba);
        preview.set_depth(png::BitDepth::Eight);
        preview
            .write_header()
            .unwrap()
            .write_image_data(&sheet)
            .unwrap();
    }
    let file = fs::File::create(dir.join(if reacting && moving {
        "chase.png"
    } else if reward == 1 {
        "petting.png"
    } else if reward == 2 {
        "eating.png"
    } else if reacting {
        "watch.png"
    } else if moving {
        "motion.png"
    } else {
        "companions.png"
    }))
    .unwrap();
    let mut png = png::Encoder::new(BufWriter::new(file), width as u32, (rows.len() * N) as u32);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
}
