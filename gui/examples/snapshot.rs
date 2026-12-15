//! Render every screen offscreen to PNGs (no Screen Recording permission needed).
//! cargo run -p yeet-gui --example snapshot -- <out dir>
use gpui::{AppContext, VisualTestAppContext, px, size};
use yeet_gui::app::YeetApp;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let mut cx = VisualTestAppContext::new(gpui_platform::current_platform(false));
    for name in ["idle", "notice", "running", "done", "extracted", "failed"] {
        let w = cx
            .open_offscreen_window(size(px(1000.), px(660.)), |_, cx| cx.new(|cx| YeetApp::demo(name, cx)))
            .expect("open window");
        // A few frames so glyphs get rasterized into the atlas before capture.
        for _ in 0..3 {
            cx.update_window(w.into(), |_, window, _| window.refresh()).ok();
            cx.run_until_parked();
        }
        let img = cx.capture_screenshot(w.into()).expect("screenshot");
        let path = format!("{out}/{name}.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }
}
