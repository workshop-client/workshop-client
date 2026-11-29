//! PetPet slash command WASM plugin: `/petpet {user:}` generates a 128x128
//! 10-frame animated headpet GIF and attaches it to the user's message draft.
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use serde_json::{Value, json};
use std::sync::Mutex;

const LIMIT: usize = 8 * 1024 * 1024;
const SIZE: usize = 128;
const FRAMES: usize = 10;
const DEFAULT_DELAY_CS: u16 = 2; // 20 ms per frame (Vencord default)

const HAND_PNGS: [&[u8]; 5] = [
    include_bytes!("../assets/hand0.png"),
    include_bytes!("../assets/hand1.png"),
    include_bytes!("../assets/hand2.png"),
    include_bytes!("../assets/hand3.png"),
    include_bytes!("../assets/hand4.png"),
];

static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[link(wasm_import_module = "workshop")]
unsafe extern "C" {
    fn call(ptr: *const u8, len: i32, out: *mut u8, capacity: i32) -> i32;
}

fn host(request: Value) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap_or_default();
    let capacity = match request["op"].as_str() {
        Some("http_get_bytes" | "http_get" | "storage_get") => LIMIT,
        _ => 65_536,
    };
    let mut output = vec![0u8; capacity];
    let length = unsafe {
        call(
            bytes.as_ptr(),
            bytes.len() as i32,
            output.as_mut_ptr(),
            output.len() as i32,
        )
    };
    if length < 0 || length as usize > output.len() {
        return Value::Null;
    }
    serde_json::from_slice(&output[..length as usize]).unwrap_or(Value::Null)
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_abi_version() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_start() {}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_buffer() -> *mut u8 {
    let mut input = INPUT.lock().unwrap();
    input.resize(LIMIT, 0);
    input.as_mut_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn workshop_event(length: i32) -> i32 {
    if length < 0 || length as usize > LIMIT {
        return -1;
    }
    let mut input = INPUT.lock().unwrap();
    let Ok(request) = serde_json::from_slice::<Value>(&input[..length as usize]) else {
        return -1;
    };
    let result = handle(request);
    let Ok(bytes) = serde_json::to_vec(&result) else {
        return -1;
    };
    if bytes.len() > LIMIT {
        return -1;
    }
    input[..bytes.len()].copy_from_slice(&bytes);
    bytes.len() as i32
}

fn handle(request: Value) -> Value {
    match request["type"].as_str().unwrap_or("") {
        "commands" => json!([
            {
                "name": "petpet",
                "description": "Create a headpet GIF of a user and attach it to your message.",
                "options": [
                    {
                        "name": "user",
                        "type": "user",
                        "description": "The user to pet",
                        "required": true
                    }
                ]
            }
        ]),
        "command" if request["name"].as_str() == Some("petpet") => run_petpet(&request),
        _ => Value::Null,
    }
}

fn run_petpet(request: &Value) -> Value {
    let avatar_url = resolve_avatar_url(request);
    let Some(avatar_url) = avatar_url else {
        return json!({ "error": "Could not resolve an avatar URL for the selected user." });
    };

    let fetched = host(json!({
        "op": "http_get_bytes",
        "url": avatar_url,
    }));
    let status = fetched["status"].as_u64().unwrap_or(0);
    let Some(b64) = fetched["data_base64"].as_str() else {
        return json!({ "error": format!("Failed to fetch avatar image (status {status}).") });
    };
    let Some(avatar_png) = base64_decode(b64) else {
        return json!({ "error": "Avatar response was not valid base64." });
    };

    let Ok(avatar) = decode_png_rgba(&avatar_png) else {
        return json!({ "error": "Failed to decode avatar PNG." });
    };

    let mut hands = Vec::with_capacity(HAND_PNGS.len());
    for raw in HAND_PNGS {
        let Ok(img) = decode_png_rgba(raw) else {
            return json!({ "error": "Failed to decode bundled hand sprite." });
        };
        hands.push(img);
    }

    let Ok(gif_bytes) = render_petpet_gif(&avatar, &hands) else {
        return json!({ "error": "Failed to encode petpet GIF." });
    };

    json!({
        "attach": [
            {
                "filename": "petpet.gif",
                "mime_type": "image/gif",
                "data_base64": base64_encode(&gif_bytes),
            }
        ]
    })
}

fn resolve_avatar_url(request: &Value) -> Option<String> {
    if let Some(url) = request["options"]["user"]["avatar_url"].as_str()
        && !url.is_empty()
    {
        return Some(url.to_owned());
    }
    if let Some(uid) = request["options"]["user"]["id"].as_str()
        && !uid.is_empty()
    {
        let info = host(json!({ "op": "user_info", "user_id": uid }));
        if let Some(url) = info["avatar_url"].as_str()
            && !url.is_empty()
        {
            return Some(url.to_owned());
        }
    }
    if let Some(url) = request["current_user"]["avatar_url"].as_str()
        && !url.is_empty()
    {
        return Some(url.to_owned());
    }
    None
}

struct RgbaImage {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

fn decode_png_rgba(bytes: &[u8]) -> Result<RgbaImage, ()> {
    let mut decoder = png::Decoder::new(bytes);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|_| ())?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|_| ())?;
    let raw = &buf[..info.buffer_size()];
    let width = info.width as usize;
    let height = info.height as usize;
    if width == 0 || height == 0 || width > 2048 || height > 2048 {
        return Err(());
    }

    let mut rgba = Vec::with_capacity(width * height * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return Err(()),
    }

    if rgba.len() != width * height * 4 {
        return Err(());
    }
    Ok(RgbaImage {
        width,
        height,
        data: rgba,
    })
}

fn sample_bilinear(img: &RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let x = (u * img.width as f32 - 0.5).clamp(0.0, (img.width - 1) as f32);
    let y = (v * img.height as f32 - 0.5).clamp(0.0, (img.height - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(img.width - 1);
    let y1 = (y0 + 1).min(img.height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let idx = |px: usize, py: usize| (py * img.width + px) * 4;
    let c00 = &img.data[idx(x0, y0)..idx(x0, y0) + 4];
    let c10 = &img.data[idx(x1, y0)..idx(x1, y0) + 4];
    let c01 = &img.data[idx(x0, y1)..idx(x0, y1) + 4];
    let c11 = &img.data[idx(x1, y1)..idx(x1, y1) + 4];

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    // Premultiplied alpha interpolation prevents dark color bleed around transparent edges.
    let mut out = [0.0f32; 4];
    let a00 = c00[3] as f32 / 255.0;
    let a10 = c10[3] as f32 / 255.0;
    let a01 = c01[3] as f32 / 255.0;
    let a11 = c11[3] as f32 / 255.0;
    let a = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
    out[3] = a;
    if a > 1e-4 {
        for ch in 0..3 {
            let p = c00[ch] as f32 * a00 * w00
                + c10[ch] as f32 * a10 * w10
                + c01[ch] as f32 * a01 * w01
                + c11[ch] as f32 * a11 * w11;
            out[ch] = (p / a).clamp(0.0, 255.0);
        }
    }
    out
}

fn blend_over(dst: &mut [u8; 4], src: [f32; 4]) {
    let sa = src[3].clamp(0.0, 1.0);
    if sa <= 1e-4 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-4 {
        *dst = [0, 0, 0, 0];
        return;
    }
    for ch in 0..3 {
        let blended = (src[ch] * sa + dst[ch] as f32 * da * (1.0 - sa)) / out_a;
        dst[ch] = blended.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn render_petpet_gif(avatar: &RgbaImage, hands: &[RgbaImage]) -> Result<Vec<u8>, ()> {
    let mut output = Vec::new();
    {
        let mut encoder =
            Encoder::new(&mut output, SIZE as u16, SIZE as u16, &[]).map_err(|_| ())?;
        encoder.set_repeat(Repeat::Infinite).map_err(|_| ())?;

        let mut canvas = vec![0u8; SIZE * SIZE * 4];
        for i in 0..FRAMES {
            canvas.fill(0);

            let j = if i < FRAMES / 2 { i } else { FRAMES - i } as f32;
            let width_scale = 0.8 + j * 0.02;
            let height_scale = 0.8 - j * 0.05;
            let offset_x = ((1.0 - width_scale) * 0.5 + 0.1) * SIZE as f32;
            let offset_y = (1.0 - height_scale - 0.08) * SIZE as f32;
            let draw_w = width_scale * SIZE as f32;
            let draw_h = height_scale * SIZE as f32;

            // Draw squashed avatar
            let min_x = (offset_x.floor() as isize).clamp(0, SIZE as isize) as usize;
            let max_x = ((offset_x + draw_w).ceil() as isize).clamp(0, SIZE as isize) as usize;
            let min_y = (offset_y.floor() as isize).clamp(0, SIZE as isize) as usize;
            let max_y = ((offset_y + draw_h).ceil() as isize).clamp(0, SIZE as isize) as usize;

            for y in min_y..max_y {
                let v = (y as f32 + 0.5 - offset_y) / draw_h;
                if !(0.0..=1.0).contains(&v) {
                    continue;
                }
                for x in min_x..max_x {
                    let u = (x as f32 + 0.5 - offset_x) / draw_w;
                    if !(0.0..=1.0).contains(&u) {
                        continue;
                    }
                    let sample = sample_bilinear(avatar, u, v);
                    let p = (y * SIZE + x) * 4;
                    let mut px = [canvas[p], canvas[p + 1], canvas[p + 2], canvas[p + 3]];
                    blend_over(&mut px, sample);
                    canvas[p..p + 4].copy_from_slice(&px);
                }
            }

            // Composite hand sprite frame
            let hand = &hands[(i / 2).min(hands.len() - 1)];
            for y in 0..SIZE {
                let v = (y as f32 + 0.5) / SIZE as f32;
                for x in 0..SIZE {
                    let u = (x as f32 + 0.5) / SIZE as f32;
                    let sample = sample_bilinear(hand, u, v);
                    if sample[3] <= 1e-4 {
                        continue;
                    }
                    let p = (y * SIZE + x) * 4;
                    let mut px = [canvas[p], canvas[p + 1], canvas[p + 2], canvas[p + 3]];
                    blend_over(&mut px, sample);
                    canvas[p..p + 4].copy_from_slice(&px);
                }
            }

            // GIF uses 1-bit transparency: binarize alpha cleanly to avoid dark fringes.
            for px in canvas.chunks_exact_mut(4) {
                if px[3] < 64 {
                    px[0] = 0;
                    px[1] = 0;
                    px[2] = 0;
                    px[3] = 0;
                } else {
                    px[3] = 255;
                }
            }

            let mut frame = Frame::from_rgba_speed(SIZE as u16, SIZE as u16, &mut canvas, 10);
            frame.delay = DEFAULT_DELAY_CS;
            frame.dispose = DisposalMethod::Background;
            encoder.write_frame(&frame).map_err(|_| ())?;
        }
    }
    Ok(output)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}
