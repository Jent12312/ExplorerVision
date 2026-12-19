use std::fs;
use std::io::Cursor;
use std::path::Path;

use image::{ImageBuffer, ImageFormat, Rgba};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

const SIZES: &[u32] = &[16, 24, 32, 48, 64, 128, 256];

struct BrandVariant {
    out_path: &'static str,
    folder_stops: [&'static str; 3],
    tag_stops: [&'static str; 3],
    rim_stops: [&'static str; 3],
    rim_opacities: [f32; 3],
    eyelet_rim: &'static str,
    eyelet_opacity: f32,
    rim_width: f32,
    use_shadow: bool,
}

fn build_svg(v: &BrandVariant) -> String {
    let shadow_filter = if v.use_shadow {
        r##"<filter id="drop" x="-15%" y="-15%" width="130%" height="130%">
      <feDropShadow dx="0" dy="6" stdDeviation="6" flood-color="#000000" flood-opacity="0.38"/>
    </filter>"##
    } else {
        ""
    };
    let filter_attr = if v.use_shadow {
        r#" filter="url(#drop)""#
    } else {
        ""
    };

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">
  <defs>
    <path id="glyphFolder" d="M 0 12 Q 0 0 12 0 H 60 L 78 18 H 119 L 64 73 L 119 128 H 12 Q 0 128 0 116 Z"/>
    <path id="glyphTag" d="M 84 73 L 139 18 H 148 Q 160 18 160 30 V 97 L 134 123 Z"/>
    <mask id="tagHoleMask">
      <rect x="-10" y="-10" width="180" height="150" fill="#FFFFFF"/>
      <circle cx="134" cy="56" r="11.5" fill="#000000"/>
    </mask>
    <linearGradient id="folderGrad" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{f0}"/>
      <stop offset="55%" stop-color="{f1}"/>
      <stop offset="100%" stop-color="{f2}"/>
    </linearGradient>
    <linearGradient id="tagGrad" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{t0}"/>
      <stop offset="55%" stop-color="{t1}"/>
      <stop offset="100%" stop-color="{t2}"/>
    </linearGradient>
    <linearGradient id="rimGrad" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{r0}" stop-opacity="{ro0}"/>
      <stop offset="50%" stop-color="{r1}" stop-opacity="{ro1}"/>
      <stop offset="100%" stop-color="{r2}" stop-opacity="{ro2}"/>
    </linearGradient>
    {shadow_filter}
  </defs>
  <g transform="translate(13, 36) scale(1.4375)"{filter_attr}>
    <use href="#glyphFolder" fill="url(#folderGrad)"/>
    <use href="#glyphFolder" fill="none" stroke="url(#rimGrad)" stroke-width="{rw}"/>
    <use href="#glyphTag" fill="url(#tagGrad)" mask="url(#tagHoleMask)"/>
    <use href="#glyphTag" fill="none" stroke="url(#rimGrad)" stroke-width="{rw}"/>
    <circle cx="134" cy="56" r="11.5" fill="none" stroke="{eye}" stroke-opacity="{eo}" stroke-width="1.15"/>
  </g>
</svg>"##,
        f0 = v.folder_stops[0],
        f1 = v.folder_stops[1],
        f2 = v.folder_stops[2],
        t0 = v.tag_stops[0],
        t1 = v.tag_stops[1],
        t2 = v.tag_stops[2],
        r0 = v.rim_stops[0],
        r1 = v.rim_stops[1],
        r2 = v.rim_stops[2],
        ro0 = v.rim_opacities[0],
        ro1 = v.rim_opacities[1],
        ro2 = v.rim_opacities[2],
        rw = v.rim_width,
        eye = v.eyelet_rim,
        eo = v.eyelet_opacity,
    )
}

fn render_svg_to_rgba(svg_str: &str, size: u32) -> Vec<u8> {
    let opts = usvg::Options::default();
    let tree = usvg::Tree::from_data(svg_str.as_bytes(), &opts).expect("valid SVG");
    let mut pixmap = Pixmap::new(size, size).expect("pixmap");
    let svg_size = tree.size();
    let sx = size as f32 / svg_size.width();
    let sy = size as f32 / svg_size.height();
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    let mut rgba = pixmap.take();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = 255.0 / (a as f32);
            px[0] = ((px[0] as f32) * af).round().clamp(0.0, 255.0) as u8;
            px[1] = ((px[1] as f32) * af).round().clamp(0.0, 255.0) as u8;
            px[2] = ((px[2] as f32) * af).round().clamp(0.0, 255.0) as u8;
        }
    }
    rgba
}

fn encode_dib_32(rgba: &[u8], size: u32) -> Vec<u8> {
    let s = size as usize;
    let and_row_bytes = ((s + 31) / 32) * 4;
    let and_size = and_row_bytes * s;
    let mut out = Vec::with_capacity(40 + s * s * 4 + and_size);

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (doubled for XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&((s * s * 4 + and_size) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // Bottom-up BGRA pixels
    for y in (0..s).rev() {
        let row_start = y * s * 4;
        for x in 0..s {
            let idx = row_start + x * 4;
            out.push(rgba[idx + 2]); // B
            out.push(rgba[idx + 1]); // G
            out.push(rgba[idx]); // R
            out.push(rgba[idx + 3]); // A
        }
    }

    // AND mask (all 0s; 32-bit alpha channel controls transparency)
    out.resize(out.len() + and_size, 0);
    out
}

fn encode_png(rgba: &[u8], size: u32) -> Vec<u8> {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_raw(size, size, rgba.to_vec()).expect("valid image buffer");
    let mut buf = Vec::new();
    let mut cursor = Cursor::new(&mut buf);
    img.write_to(&mut cursor, ImageFormat::Png)
        .expect("PNG encode");
    buf
}

fn build_ico(svg_str: &str) -> Vec<u8> {
    let mut frames: Vec<(u32, Vec<u8>)> = Vec::with_capacity(SIZES.len());
    for &size in SIZES {
        let rgba = render_svg_to_rgba(svg_str, size);
        let bytes = if size >= 256 {
            encode_png(&rgba, size)
        } else {
            encode_dib_32(&rgba, size)
        };
        frames.push((size, bytes));
    }

    let count = frames.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // Type = ICO
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = (6 + frames.len() * 16) as u32;
    for (size, data) in &frames {
        let dim_byte = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim_byte);
        out.push(dim_byte);
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }

    for (_, data) in frames {
        out.extend_from_slice(&data);
    }

    out
}

fn main() {
    let variants = [
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Violet.ico",
            folder_stops: ["#8748FF", "#7B3FF2", "#652AD9"],
            tag_stops: ["#BB7CFF", "#A85CFF", "#8F3EE8"],
            rim_stops: ["#E9D5FF", "#C4B5FD", "#A855F7"],
            rim_opacities: [0.45, 0.28, 0.35],
            eyelet_rim: "#F3E8FF",
            eyelet_opacity: 0.45,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Indigo.ico",
            folder_stops: ["#6366F1", "#4F46E5", "#3730A3"],
            tag_stops: ["#818CF8", "#6366F1", "#4F46E5"],
            rim_stops: ["#E0E7FF", "#A5B4FC", "#6366F1"],
            rim_opacities: [0.48, 0.30, 0.35],
            eyelet_rim: "#E0E7FF",
            eyelet_opacity: 0.48,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Lavender.ico",
            folder_stops: ["#A78BFA", "#8B5CF6", "#7C3AED"],
            tag_stops: ["#DDD6FE", "#C4B5FD", "#A78BFA"],
            rim_stops: ["#F5F3FF", "#DDD6FE", "#C4B5FD"],
            rim_opacities: [0.55, 0.35, 0.38],
            eyelet_rim: "#F5F3FF",
            eyelet_opacity: 0.50,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Magenta.ico",
            folder_stops: ["#EC4899", "#DB2777", "#BE185D"],
            tag_stops: ["#F472B6", "#EC4899", "#DB2777"],
            rim_stops: ["#FCE7F3", "#F9A8D4", "#F472B6"],
            rim_opacities: [0.48, 0.30, 0.35],
            eyelet_rim: "#FCE7F3",
            eyelet_opacity: 0.48,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Cyan.ico",
            folder_stops: ["#06B6D4", "#0284C7", "#0369A1"],
            tag_stops: ["#38BDF8", "#22D3EE", "#0EA5E9"],
            rim_stops: ["#E0F2FE", "#7DD3FC", "#38BDF8"],
            rim_opacities: [0.48, 0.30, 0.35],
            eyelet_rim: "#E0F2FE",
            eyelet_opacity: 0.48,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "Icons/Brand/ExplorerVision Emerald.ico",
            folder_stops: ["#10B981", "#059669", "#047857"],
            tag_stops: ["#34D399", "#10B981", "#059669"],
            rim_stops: ["#D1FAE5", "#6EE7B7", "#34D399"],
            rim_opacities: [0.48, 0.30, 0.35],
            eyelet_rim: "#D1FAE5",
            eyelet_opacity: 0.48,
            rim_width: 1.4,
            use_shadow: true,
        },
        BrandVariant {
            out_path: "crates/explorer-tags-core/assets/brand_folder_template.ico",
            folder_stops: ["#7A7A7A", "#686868", "#545454"],
            tag_stops: ["#ACACAC", "#989898", "#808080"],
            rim_stops: ["#C8C8C8", "#B4B4B4", "#9E9E9E"],
            rim_opacities: [0.55, 0.35, 0.35],
            eyelet_rim: "#C8C8C8",
            eyelet_opacity: 0.45,
            rim_width: 1.4,
            use_shadow: false,
        },
    ];

    for v in &variants {
        let svg = build_svg(v);
        let ico = build_ico(&svg);
        let p = Path::new(v.out_path);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(p, &ico).expect("write ico");
        println!("Generated {} ({} bytes)", v.out_path, ico.len());
    }
}
