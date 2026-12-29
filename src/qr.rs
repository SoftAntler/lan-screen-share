pub fn render_qr_svg(text: &str) -> String {
    let bytes = text.as_bytes();
    let version = select_version(bytes.len());
    let (size, data_cap, ec_len, align_pos) = version_params(version);
    let data = encode_byte_mode(bytes, data_cap);
    let ec = rs_compute_ec(&data, ec_len);

    let mut codewords = Vec::with_capacity(data.len() + ec.len());
    codewords.extend_from_slice(&data);
    codewords.extend_from_slice(&ec);

    let mut modules = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    draw_finder(&mut modules, &mut is_func, size, 0, 0);
    draw_finder(&mut modules, &mut is_func, size, size - 7, 0);
    draw_finder(&mut modules, &mut is_func, size, 0, size - 7);

    for i in 8..(size - 8) {
        set_func(&mut modules, &mut is_func, size, i, 6, i % 2 == 0);
        set_func(&mut modules, &mut is_func, size, 6, i, i % 2 == 0);
    }

    if let Some(ap) = align_pos {
        draw_alignment(&mut modules, &mut is_func, size, ap, ap);
    }

    set_func(&mut modules, &mut is_func, size, 8, size - 8, true);
    reserve_format(&mut is_func, size);
    place_data(&mut modules, &is_func, size, &codewords);

    let mask = 0u8;
    apply_mask(&mut modules, &is_func, size, mask);
    draw_format(&mut modules, size, mask);

    let quiet = 2usize;
    let total = size + quiet * 2;
    let mut path = String::new();
    for y in 0..size {
        for x in 0..size {
            if modules[y * size + x] {
                path.push_str(&format!("M{},{}h1v1h-1z", x + quiet, y + quiet));
            }
        }
    }

    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {t} {t}\" width=\"148\" height=\"148\" shape-rendering=\"crispEdges\"><rect width=\"{t}\" height=\"{t}\" rx=\"2\" fill=\"#ffffff\"/><path d=\"{p}\" fill=\"#0b0e14\"/></svg>",
        t = total,
        p = path
    )
}

fn select_version(byte_len: usize) -> usize {
    if byte_len <= 17 {
        1
    } else if byte_len <= 32 {
        2
    } else if byte_len <= 53 {
        3
    } else {
        4
    }
}

fn version_params(version: usize) -> (usize, usize, usize, Option<usize>) {
    match version {
        1 => (21, 19, 7, None),
        2 => (25, 34, 10, Some(18)),
        3 => (29, 55, 15, Some(22)),
        _ => (33, 80, 20, Some(26)),
    }
}

fn encode_byte_mode(bytes: &[u8], data_cap: usize) -> Vec<u8> {
    let max_bytes = data_cap.saturating_sub(2);
    let slice = &bytes[..bytes.len().min(max_bytes)];
    let mut bits: Vec<bool> = Vec::with_capacity(data_cap * 8);

    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, slice.len() as u32, 8);
    for &b in slice {
        push_bits(&mut bits, b as u32, 8);
    }

    let max_bits = data_cap * 8;
    let term = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut out = Vec::with_capacity(data_cap);
    for chunk in bits.chunks(8) {
        let mut val = 0u8;
        for &bit in chunk {
            val = (val << 1) | u8::from(bit);
        }
        out.push(val);
    }

    let pads = [0xECu8, 0x11u8];
    let mut pad_idx = 0;
    while out.len() < data_cap {
        out.push(pads[pad_idx % 2]);
        pad_idx += 1;
    }
    out
}

fn push_bits(bits: &mut Vec<bool>, val: u32, len: usize) {
    for i in (0..len).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let hi = (x & 0x80) != 0;
        x <<= 1;
        if hi {
            x ^= 0x1D;
        }
        y >>= 1;
    }
    z
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &coef) in poly.iter().enumerate() {
            next[i] ^= coef;
            next[i + 1] ^= gf_mul(coef, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_compute_ec(data: &[u8], ec_len: usize) -> Vec<u8> {
    let poly_gen = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(poly_gen[i + 1], factor);
        }
    }
    rem
}

fn set_func(modules: &mut [bool], is_func: &mut [bool], size: usize, x: usize, y: usize, val: bool) {
    if x < size && y < size {
        modules[y * size + x] = val;
        is_func[y * size + x] = true;
    }
}

fn draw_finder(modules: &mut [bool], is_func: &mut [bool], size: usize, ox: usize, oy: usize) {
    for dy in -1i32..=7 {
        for dx in -1i32..=7 {
            let nx = ox as i32 + dx;
            let ny = oy as i32 + dy;
            if nx < 0 || ny < 0 || nx >= size as i32 || ny >= size as i32 {
                continue;
            }
            let dark = if dx == -1 || dx == 7 || dy == -1 || dy == 7 {
                false
            } else if dx == 0 || dx == 6 || dy == 0 || dy == 6 {
                true
            } else {
                (2..=4).contains(&dx) && (2..=4).contains(&dy)
            };
            set_func(modules, is_func, size, nx as usize, ny as usize, dark);
        }
    }
}

fn draw_alignment(modules: &mut [bool], is_func: &mut [bool], size: usize, cx: usize, cy: usize) {
    for dy in -2i32..=2 {
        for dx in -2i32..=2 {
            let nx = (cx as i32 + dx) as usize;
            let ny = (cy as i32 + dy) as usize;
            let dist = dx.abs().max(dy.abs());
            set_func(modules, is_func, size, nx, ny, dist != 1);
        }
    }
}

fn reserve_format(is_func: &mut [bool], size: usize) {
    for i in 0..9 {
        if i != 6 {
            is_func[8 * size + i] = true;
            is_func[i * size + 8] = true;
        }
    }
    for i in (size - 8)..size {
        is_func[8 * size + i] = true;
        is_func[i * size + 8] = true;
    }
}

fn place_data(modules: &mut [bool], is_func: &[bool], size: usize, codewords: &[u8]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size - 1) as i32;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for col_off in 0..2 {
                let x = (right - col_off) as usize;
                if !is_func[y * size + x] {
                    let bit = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[y * size + x] = bit;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
        upward = !upward;
    }
}

fn apply_mask(modules: &mut [bool], is_func: &[bool], size: usize, mask: u8) {
    for y in 0..size {
        for x in 0..size {
            if is_func[y * size + x] {
                continue;
            }
            let invert = match mask {
                0 => (x + y) % 2 == 0,
                _ => false,
            };
            if invert {
                modules[y * size + x] = !modules[y * size + x];
            }
        }
    }
}

fn draw_format(modules: &mut [bool], size: usize, mask: u8) {
    let data = ((0b01u32) << 3) | (mask as u32 & 0b111);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    for i in 0..6 {
        modules[i * size + 8] = ((bits >> i) & 1) != 0;
    }
    modules[7 * size + 8] = ((bits >> 6) & 1) != 0;
    modules[8 * size + 8] = ((bits >> 7) & 1) != 0;
    modules[8 * size + 7] = ((bits >> 8) & 1) != 0;
    for i in 9..15 {
        modules[8 * size + (14 - i)] = ((bits >> i) & 1) != 0;
    }

    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = ((bits >> i) & 1) != 0;
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = ((bits >> i) & 1) != 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_qr_svg_with_pin_url() {
        let svg = render_qr_svg("http://192.168.1.50:8088/?pin=4829");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("<path d=\"M"));
    }
}
