//! Dev tool: replay captured terminal output through a VT emulator and save
//! what the screen would show as a PNG (block glyphs only; text is not drawn).
//!
//! usage: vtshot <capture.bin> <rows> <cols> <out.png>

use std::num::NonZeroU16;

fn rgb(color: vt100::Color, default: [u8; 3]) -> [u8; 3] {
    match color {
        vt100::Color::Rgb(r, g, b) => [r, g, b],
        _ => default,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bytes = std::fs::read(&args[1]).expect("read capture");
    let rows: u16 = args[2].parse().unwrap();
    let cols: u16 = args[3].parse().unwrap();
    let mut parser = vt100::Parser::new(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap(), 0);
    parser.process(&bytes);
    let screen = parser.screen();

    // 4x8 pixels per cell: each quadrant is 2x4.
    let (w, h) = (cols as usize * 4, rows as usize * 8);
    let mut px = vec![0u8; w * h * 3];
    const GLYPHS: [&str; 16] = [" ", "▘", "▝", "▀", "▖", "▌", "▞", "▛", "▗", "▚", "▐", "▜", "▄", "▙", "▟", "█"];
    for row in 0..rows {
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else { continue };
            let bg = rgb(cell.bgcolor(), [0, 0, 0]);
            let fg = rgb(cell.fgcolor(), [200, 200, 200]);
            let mask = GLYPHS.iter().position(|g| *g == cell.contents()).unwrap_or(0);
            for qy in 0..2 {
                for qx in 0..2 {
                    let on = mask & (1 << (qy * 2 + qx)) != 0;
                    let c = if on { fg } else { bg };
                    for y in 0..4 {
                        for x in 0..2 {
                            let i = ((row as usize * 8 + qy * 4 + y) * w + col as usize * 4 + qx * 2 + x) * 3;
                            px[i..i + 3].copy_from_slice(&c);
                        }
                    }
                }
            }
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(&args[4]).unwrap());
    let mut enc = png::Encoder::new(file, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&px).unwrap();

    println!("row 0   : {:?}", screen.contents_between(0, 0, 0, cols));
    println!("last row: {:?}", screen.contents_between(rows - 1, 0, rows - 1, cols));
    // With a fifth argument, also print the whole screen as text.
    if args.len() > 5 {
        println!("{}", screen.contents());
    }
    println!("alt screen: {}  cursor hidden: {}", screen.alternate_screen(), screen.hide_cursor());
}
