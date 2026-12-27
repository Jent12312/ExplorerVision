use crate::config::NoisePattern;

/// Seamless tileable premultiplied BGRA texture (`4 * width * height` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoiseTile {
    pub width: u32,
    pub height: u32,
    pub bgra_premul: Vec<u8>,
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
fn rand_unit_f32(state: &mut u64) -> f32 {
    let v = (splitmix64(state) >> 40) as u32;
    (v as f32) * (1.0 / 16_777_216.0)
}

/// Generates a deterministic, tileable 256x256 (or `size`x`size`) silky frosted Blue Noise texture in premultiplied BGRA.
pub fn generate_blue_noise_tile(pattern: NoisePattern, size: u32) -> NoiseTile {
    let n = size.max(16) as usize;
    let total = n * n;
    let mut rng = match pattern {
        NoisePattern::FineSand => 0x1A2B_3C4D_5E6F_7081u64,
        NoisePattern::CoarseMatte => 0x2B3C_4D5E_6F70_8192u64,
        NoisePattern::RoughFrost => 0x3C4D_5E6F_7081_92A3u64,
    };

    let mut white = vec![0.0f32; total];
    for v in &mut white {
        *v = rand_unit_f32(&mut rng);
    }

    // CoarseMatte: 2x2 micro-clusters smoothed by a 3x3 toroidal pass before high-pass for silky etched glass.
    if pattern == NoisePattern::CoarseMatte {
        let mut clustered = vec![0.0f32; total];
        for y in (0..n).step_by(2) {
            for x in (0..n).step_by(2) {
                let avg = 0.25
                    * (white[y * n + x]
                        + white[y * n + ((x + 1) % n)]
                        + white[((y + 1) % n) * n + x]
                        + white[((y + 1) % n) * n + ((x + 1) % n)]);
                for dy in 0..2 {
                    for dx in 0..2 {
                        let yy = (y + dy) % n;
                        let xx = (x + dx) % n;
                        clustered[yy * n + xx] = 0.65 * avg + 0.35 * white[yy * n + xx];
                    }
                }
            }
        }
        let mut smoothed = vec![0.0f32; total];
        for y in 0..n {
            for x in 0..n {
                let mut sum = 0.0f32;
                for ky in -1isize..=1 {
                    let yy = (y as isize + ky).rem_euclid(n as isize) as usize;
                    for kx in -1isize..=1 {
                        let xx = (x as isize + kx).rem_euclid(n as isize) as usize;
                        sum += clustered[yy * n + xx];
                    }
                }
                smoothed[y * n + x] = sum / 9.0;
            }
        }
        white = smoothed;
    }

    // Toroidal high-pass filter (removes low-frequency clumping -> blue-noise spectrum).
    let radius: isize = match pattern {
        NoisePattern::FineSand => 1,
        NoisePattern::CoarseMatte => 2,
        NoisePattern::RoughFrost => 2,
    };
    let kernel_area = ((2 * radius + 1) * (2 * radius + 1)) as f32;

    let mut highpass = vec![0.0f32; total];
    for y in 0..n {
        for x in 0..n {
            let mut sum = 0.0f32;
            for ky in -radius..=radius {
                let yy = (y as isize + ky).rem_euclid(n as isize) as usize;
                for kx in -radius..=radius {
                    let xx = (x as isize + kx).rem_euclid(n as isize) as usize;
                    sum += white[yy * n + xx];
                }
            }
            let mean = sum / kernel_area;
            let mut hp = white[y * n + x] - mean;
            if pattern == NoisePattern::RoughFrost {
                let diag = white[((y + 1) % n) * n + ((x + 1) % n)] - white[y * n + x];
                hp = 0.72 * hp + 0.32 * diag;
            }
            highpass[y * n + x] = hp;
        }
    }

    let gain = match pattern {
        NoisePattern::FineSand => 1.35,
        NoisePattern::CoarseMatte => 1.85,
        NoisePattern::RoughFrost => 2.25,
    };

    let mut bgra_premul = Vec::with_capacity(total * 4);
    for &hp in &highpass {
        let s = (hp * gain).clamp(-1.0, 1.0);
        let u = s * 0.5 + 0.5;
        let (luma_f, alpha_f) = match pattern {
            NoisePattern::FineSand => (175.0 + u * 80.0, 10.0 + s.abs().powf(0.85) * 62.0),
            NoisePattern::CoarseMatte => (165.0 + u * 85.0, 16.0 + s.abs().powf(0.80) * 78.0),
            NoisePattern::RoughFrost => (150.0 + u * 105.0, 18.0 + s.abs().powf(0.75) * 110.0),
        };
        let luma = luma_f.clamp(120.0, 255.0) as u8;
        let alpha = alpha_f.clamp(4.0, 255.0) as u8;
        let premul = ((luma as u16 * alpha as u16 + 127) / 255) as u8;
        bgra_premul.push(premul); // B
        bgra_premul.push(premul); // G
        bgra_premul.push(premul); // R
        bgra_premul.push(alpha);  // A
    }

    NoiseTile {
        width: n as u32,
        height: n as u32,
        bgra_premul,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_noise_patterns_distinct_and_valid_premul_bgra() {
        let fine = generate_blue_noise_tile(NoisePattern::FineSand, 64);
        let coarse = generate_blue_noise_tile(NoisePattern::CoarseMatte, 64);
        let rough = generate_blue_noise_tile(NoisePattern::RoughFrost, 64);

        assert_ne!(fine.bgra_premul, coarse.bgra_premul);
        assert_ne!(fine.bgra_premul, rough.bgra_premul);
        assert_ne!(coarse.bgra_premul, rough.bgra_premul);

        for tile in [&fine, &coarse, &rough] {
            assert_eq!(tile.bgra_premul.len(), (tile.width * tile.height * 4) as usize);
            let mut non_zero_alpha = 0usize;
            for px in tile.bgra_premul.as_chunks::<4>().0 {
                let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
                assert!(b <= a && g <= a && r <= a, "premul invariant violated: {px:?}");
                if a > 0 {
                    non_zero_alpha += 1;
                    let unpremul_luma = (b as u32 * 255) / (a as u32);
                    assert!(unpremul_luma >= 115, "harsh dark pixel found: luma={unpremul_luma}");
                }
            }
            assert_eq!(non_zero_alpha, (tile.width * tile.height) as usize);
        }

        let fine_mean_alpha: f64 = fine
            .bgra_premul
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[3] as f64)
            .sum::<f64>()
            / (fine.width * fine.height) as f64;
        assert!(
            fine_mean_alpha < 95.0,
            "FineSand alpha too harsh: mean={fine_mean_alpha}"
        );
    }

    #[test]
    fn test_noise_tile_high_frequency_no_dc_bias() {
        let tile = generate_blue_noise_tile(NoisePattern::FineSand, 64);
        let n = tile.width as usize;
        let block = 16usize;
        let mut block_means = Vec::new();
        for by in 0..(n / block) {
            for bx in 0..(n / block) {
                let mut sum = 0f64;
                for y in 0..block {
                    for x in 0..block {
                        let idx = ((by * block + y) * n + (bx * block + x)) * 4;
                        let a = tile.bgra_premul[idx + 3].max(1) as f64;
                        let luma = (tile.bgra_premul[idx] as f64 * 255.0) / a;
                        sum += luma;
                    }
                }
                block_means.push(sum / (block * block) as f64);
            }
        }
        let min_m = block_means.iter().copied().fold(f64::INFINITY, f64::min);
        let max_m = block_means.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert!(
            (max_m - min_m) < 25.0,
            "excessive low-frequency clumping across 16x16 blocks: min={min_m}, max={max_m}"
        );
    }
}
