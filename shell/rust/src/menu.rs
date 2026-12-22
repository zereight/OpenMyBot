use muda::{
    Menu, MenuEvent, MenuItem, PredefinedMenuItem as Item, Submenu,
    accelerator::{Accelerator, CMD_OR_CTRL, Code},
};

#[derive(Clone, Copy)]
pub enum Chosen {
    Settings,
    Reload,
    ZoomIn,
    ZoomOut,
    ActualSize,
}

const ITEMS: [(&str, &str, Code, Chosen); 5] = [
    ("settings", "Settings…", Code::Comma, Chosen::Settings),
    ("reload", "Reload", Code::KeyR, Chosen::Reload),
    (
        "actual-size",
        "Actual Size",
        Code::Digit0,
        Chosen::ActualSize,
    ),
    ("zoom-in", "Zoom In", Code::Equal, Chosen::ZoomIn),
    ("zoom-out", "Zoom Out", Code::Minus, Chosen::ZoomOut),
];

/// A Mac web view takes its editing and quit shortcuts from the app's menu: without one they do nothing.
pub fn install(chosen: impl Fn(Chosen) + Send + Sync + 'static) -> muda::Result<Menu> {
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some((.., item)) = ITEMS.iter().find(|(id, ..)| event.id() == *id) {
            chosen(*item);
        }
    }));
    let [settings, reload, actual_size, zoom_in, zoom_out] = ITEMS.map(|(id, label, key, _)| {
        MenuItem::with_id(
            id,
            label,
            true,
            Some(Accelerator::new(Some(CMD_OR_CTRL), key)),
        )
    });
    let app = Submenu::with_items(
        "OpenMyBot",
        true,
        &[
            &settings,
            &Item::separator(),
            &Item::hide(None),
            &Item::hide_others(None),
            &Item::show_all(None),
            &Item::separator(),
            &Item::quit(None),
        ],
    )?;
    let edit = Submenu::with_items(
        "Edit",
        true,
        &[
            &Item::undo(None),
            &Item::redo(None),
            &Item::separator(),
            &Item::cut(None),
            &Item::copy(None),
            &Item::paste(None),
            &Item::select_all(None),
        ],
    )?;
    let view = Submenu::with_items(
        "View",
        true,
        &[
            &reload,
            &Item::separator(),
            &actual_size,
            &zoom_in,
            &zoom_out,
        ],
    )?;
    let window = Submenu::with_items(
        "Window",
        true,
        &[
            &Item::minimize(None),
            &Item::fullscreen(None),
            &Item::close_window(None),
        ],
    )?;
    let menu = Menu::with_items(&[&app, &edit, &view, &window])?;
    menu.init_for_nsapp();
    window.set_as_windows_menu_for_nsapp();
    Ok(menu)
}
