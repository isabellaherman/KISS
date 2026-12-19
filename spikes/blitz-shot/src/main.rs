//! Spike: URL -> RGBA buffer on the CPU with Blitz. Prints timings; writes a PNG.
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::DocumentConfig;
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_net::Provider;
use blitz_traits::net::{NetWaker, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use blitz_traits::time::Timestamp;

struct Waker(mpsc::Sender<()>);
impl NetWaker for Waker {
    fn wake(&self, _id: usize) {
        let _ = self.0.send(());
    }
}

fn main() {
    let t0 = Instant::now();
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: blitz-shot URL [out.png] [width] [height]");
    let out = args.next().unwrap_or_else(|| "out.png".into());
    let w: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1280);
    let h: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(800);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();

    let (tx, rx) = mpsc::channel();
    let provider = Arc::new(Provider::new(Some(Arc::new(Waker(tx)))));

    let url = url::Url::parse(&url).expect("bad url");
    let (final_url, bytes) = rt
        .block_on(provider.fetch_async(Request::get(url)))
        .expect("fetch failed");
    let t_fetch = t0.elapsed();
    let html = String::from_utf8_lossy(&bytes);

    let mut doc = HtmlDocument::from_html(
        &html,
        DocumentConfig {
            viewport: Some(Viewport::new(w, h, 1.0, ColorScheme::Light)),
            base_url: Some(final_url),
            net_provider: Some(provider.clone()),
            html_parser_provider: Some(Arc::new(HtmlProvider)),
            ..Default::default()
        },
    );
    let t_parse = t0.elapsed();

    // First layout as soon as the HTML is parsed (what the user would see first).
    doc.resolve_frame(Timestamp::from_duration(t0.elapsed()));
    let t_first_layout = t0.elapsed();

    // Then let sub-resources (CSS, images, fonts) arrive.
    let deadline = Instant::now() + Duration::from_secs(8);
    while !provider.is_empty() && Instant::now() < deadline {
        let _ = rx.recv_timeout(Duration::from_millis(50));
        doc.handle_messages();
    }
    doc.handle_messages();
    doc.resolve_frame(Timestamp::from_duration(t0.elapsed()));
    let t_loaded = t0.elapsed();

    let mut renderer = VelloCpuImageRenderer::new(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let p0 = Instant::now();
    renderer.render(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, w, h, 0, 0),
        &mut buf,
    );
    let paint1 = p0.elapsed();
    // Second paint: steady-state cost of a repaint (e.g. after a scroll).
    doc.scroll_viewport_by(0.0, 200.0);
    doc.resolve_frame(Timestamp::from_duration(t0.elapsed()));
    let mut buf2 = vec![0u8; (w * h * 4) as usize];
    let p1 = Instant::now();
    renderer.render(
        |scene| blitz_paint::paint_scene(scene, &mut doc, 1.0, w, h, 0, 0),
        &mut buf2,
    );
    let paint2 = p1.elapsed();

    let file = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&buf).unwrap();

    println!(
        "fetch={:?} parse={:?} first_layout={:?} loaded={:?} paint={:?} repaint={:?} html={}KB",
        t_fetch,
        t_parse - t_fetch,
        t_first_layout - t_parse,
        t_loaded,
        paint1,
        paint2,
        bytes.len() / 1024
    );
}
