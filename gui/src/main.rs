use gpui::{
    App, Bounds, Entity, KeyBinding, Menu, MenuItem, SystemMenuType, TitlebarOptions, WindowBounds, WindowOptions,
    actions, point, prelude::*, px, size,
};
use gpui_platform::application;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use yeet_gui::app::{Cancel, NewJob, Open, Reveal, YeetApp};

actions!(yeet_app, [Quit]);

/// "file:///Users/me/My%20Stuff.yeet" -> "/Users/me/My Stuff.yeet"
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let raw = url.strip_prefix("file://")?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

fn main() {
    // Finder "Open With" / double-clicking a .yeet file arrives here, possibly before the window exists.
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
    let app = application();
    app.on_open_urls(move |urls| {
        let paths: Vec<PathBuf> = urls.iter().filter_map(|u| file_url_to_path(u)).collect();
        if !paths.is_empty() {
            let _ = tx.send(paths);
        }
    });

    app.run(move |cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-o", Open, Some("Yeet")),
            KeyBinding::new("escape", Cancel, Some("Yeet")),
            KeyBinding::new("cmd-r", Reveal, Some("Yeet")),
            KeyBinding::new("cmd-n", NewJob, Some("Yeet")),
        ]);
        cx.set_menus([
            Menu::new("yeet").items([
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit yeet", Quit),
            ]),
            Menu::new("File").items([MenuItem::action("Open…", Open)]),
        ]);

        let view: Rc<RefCell<Option<Entity<YeetApp>>>> = Rc::default();
        let bounds = Bounds::centered(None, size(px(1000.), px(660.)), cx);
        let slot = view.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(940.), px(620.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("yeet".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(24.), px(34.))),
                }),
                ..Default::default()
            },
            move |window, cx| {
                let entity = cx.new(|cx| YeetApp::new(cx));
                window.focus(&entity.read(cx).focus.clone(), cx);
                *slot.borrow_mut() = Some(entity.clone());
                entity
            },
        )
        .detach_and_log_err(cx);

        let v = view.clone();
        cx.on_action(move |_: &Open, cx| {
            if let Some(view) = v.borrow().clone() {
                view.update(cx, |app, cx| app.choose(cx));
            }
        });

        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                while let Ok(paths) = rx.try_recv() {
                    if let Some(view) = view.borrow().clone() {
                        view.update(cx, |app, cx| app.open_paths(paths, cx));
                    }
                }
            }
        })
        .detach();

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::file_url_to_path;
    use std::path::PathBuf;

    #[test]
    fn decodes_file_urls() {
        assert_eq!(file_url_to_path("file:///Users/me/My%20Stuff.yeet"), Some(PathBuf::from("/Users/me/My Stuff.yeet")));
        assert_eq!(file_url_to_path("file:///a/100%25.yeet"), Some(PathBuf::from("/a/100%.yeet")));
        assert_eq!(file_url_to_path("file:///a/bad%2"), Some(PathBuf::from("/a/bad%2")));
        assert_eq!(file_url_to_path("https://example.com"), None);
    }
}
