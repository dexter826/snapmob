#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod desktop {
    use anyhow::{Context as _, Result};
    use gpui::{
        App, AppContext, Application, AsyncApp, Context, Entity, Focusable, Global, MenuItem,
        ParentElement, Render, Styled, Window, WindowBounds, WindowHandle, WindowKind,
        WindowOptions, actions, div, px, size,
    };
    use gpui_component::{
        Root, Theme, ThemeMode,
        input::{Input, InputState},
    };
    use gpui_tray::{Icon, Tray};
    use raw_window_handle::HasWindowHandle;
    use raymob_platform::{Hotkey, PlatformError, WindowController, initialize_app, show_error};

    const APP_NAME: &str = "RayMOB";
    const WIDTH: i16 = 560;
    const HEIGHT: i16 = 80;
    const ICON: &[u8] = include_bytes!("../../../assets/icons/raymob.ico");

    actions!(raymob, [Toggle, Quit]);

    struct Popup {
        input: Entity<InputState>,
    }

    impl Render for Popup {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div()
                .flex()
                .items_center()
                .size_full()
                .p_4()
                .child(Input::new(&self.input))
        }
    }

    struct Desktop {
        window: WindowController,
        tray: Tray,
        hotkey: Option<Hotkey>,
    }

    impl Global for Desktop {}

    pub fn run() -> Result<()> {
        initialize_app()?;
        Application::new().run(|cx| {
            cx.spawn(async |cx| {
                if let Err(error) = setup(cx) {
                    show_error(&format!("Could not start RayMOB:\n{error:#}"));
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
        Ok(())
    }

    fn open_popup(cx: &mut App) -> Result<(WindowHandle<Root>, WindowController)> {
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        let popup = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                    None,
                    size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
                    cx,
                ))),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..WindowOptions::default()
            },
            |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
                window.focus(&input.focus_handle(cx));
                let popup = cx.new(|_| Popup { input });
                cx.new(|cx| Root::new(popup, window, cx))
            },
        )?;
        let controller = popup.update(cx, |_, window, cx| -> Result<_> {
            let handle = HasWindowHandle::window_handle(window)
                .map_err(|_| PlatformError::InvalidWindowHandle)?;
            let controller = WindowController::new(handle)?;
            window.on_window_should_close(cx, move |_, cx| {
                cx.foreground_executor()
                    .spawn(async move { controller.hide() })
                    .detach();
                false
            });
            Ok(controller)
        })??;
        Ok((popup, controller))
    }

    fn setup(cx: &mut AsyncApp) -> Result<()> {
        let (popup, controller) = cx.update(open_popup)??;
        // Native show/style calls can synchronously dispatch GPUI window callbacks.
        if controller.configure()? {
            popup.update(cx, |_, window, cx| {
                let theme = Theme::global_mut(cx);
                theme.background = theme.background.opacity(0.72);
                window.refresh();
            })?;
        }
        let icon = image::load_from_memory_with_format(ICON, image::ImageFormat::Ico)?.into_rgba8();
        let (width, height) = icon.dimensions();
        let icon = Icon::from_rgba(icon.into_raw(), width, height).build()?;
        cx.update(|cx| -> Result<()> {
            let tray = Tray::builder()
                .icon(icon)
                .title(APP_NAME)
                .tooltip(APP_NAME)
                .on_activate(Toggle)
                .menu(|_| {
                    vec![
                        MenuItem::action("Toggle", Toggle),
                        MenuItem::action("Quit", Quit),
                    ]
                })
                .build(cx)?;
            let (hotkey, notifications) = Hotkey::start().context("Could not register Win+V")?;
            cx.set_global(Desktop {
                window: controller,
                tray,
                hotkey: Some(hotkey),
            });
            cx.on_action(toggle);
            cx.on_action(quit);

            cx.spawn(async move |cx| {
                loop {
                    let notifications = notifications.clone();
                    if smol::unblock(move || notifications.recv()).await.is_err()
                        || cx.update(|cx| toggle(&Toggle, cx)).is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            Ok(())
        })?
    }

    fn toggle(_: &Toggle, cx: &mut App) {
        let window = cx.global::<Desktop>().window;
        cx.foreground_executor()
            .spawn(async move {
                if window.is_visible() {
                    window.hide();
                } else {
                    match window.show_centered(i32::from(WIDTH), i32::from(HEIGHT)) {
                        Ok(()) | Err(PlatformError::ForegroundDenied) => {}
                        Err(error) => show_error(&format!("Could not toggle RayMOB:\n{error:#}")),
                    }
                }
            })
            .detach();
    }

    fn quit(_: &Quit, cx: &mut App) {
        let desktop = cx.global_mut::<Desktop>();
        drop(desktop.hotkey.take());
        let tray = desktop.tray.clone();
        let _ = tray.close(cx);
        cx.quit();
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = desktop::run() {
        raymob_platform::show_error(&format!("Could not start RayMOB:\n{error:#}"));
    }
}

#[cfg(not(windows))]
fn main() {}
