//! The tray icon where there is no `StatusNotifierWatcher`: the older X11
//! tray ("system tray protocol" and `XEmbed`), the only one polybar, i3bar and
//! most window managers' bars have. The icon is a small window the bar takes
//! in; its menu is drawn here, since the bar has none.

use std::{
    error::Error,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use ab_glyph::{Font as _, FontRef, PxScale, ScaleFont as _};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
    connection::Connection as _,
    protocol::{
        Event,
        randr::ConnectionExt as _,
        xproto::{
            AtomEnum, ButtonPressEvent, ChangeWindowAttributesAux, ClientMessageEvent,
            ColormapAlloc, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, GrabMode,
            ImageFormat, PropMode, Screen, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use crate::tray::{Status, logo, on_ui};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        MANAGER,
        _NET_SYSTEM_TRAY_OPCODE,
        _NET_SYSTEM_TRAY_VISUAL,
        _XEMBED_INFO,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_CLIENT_LIST,
        _NET_ACTIVE_WINDOW,
        UTF8_STRING,
    }
}

/// The icon, kept by its own thread until the process ends.
#[derive(Debug, Clone)]
pub struct Handle {
    status: Arc<Mutex<Status>>,
    docked: Arc<AtomicBool>,
}

impl Handle {
    /// What the menu says when it opens next.
    pub fn set_status(&self, status: Status) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Whether a tray holds the icon.
    pub fn docked(&self) -> bool {
        self.docked.load(Ordering::SeqCst)
    }
}

/// Puts the icon in the X11 tray; an error when there is none.
pub fn spawn() -> Result<Handle> {
    let (conn, screen) = x11rb::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let selection = conn
        .intern_atom(false, format!("_NET_SYSTEM_TRAY_S{screen}").as_bytes())?
        .reply()?
        .atom;
    let scale = x11rb::resource_manager::new_from_default(&conn)
        .ok()
        .and_then(|db| db.get_value::<f32>("Xft.dpi", "").ok().flatten())
        .map_or(1.0, |dpi| (dpi / 96.0).clamp(1.0, 4.0));
    let handle = Handle {
        status: Arc::default(),
        docked: Arc::default(),
    };
    let mut icon = Icon {
        root: conn.setup().roots[screen].clone(),
        conn,
        atoms,
        selection,
        scale,
        window: NONE,
        menu: None,
        handle: handle.clone(),
    };
    // A new tray announces itself on the root window.
    icon.conn.change_window_attributes(
        icon.root.root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )?;
    if !icon.dock()? {
        return Err("no tray on this X11 display".into());
    }
    thread::spawn(move || {
        if let Err(error) = icon.run() {
            eprintln!("tray icon: {error}");
        }
        icon.lost();
    });
    Ok(handle)
}

struct Icon {
    conn: RustConnection,
    root: Screen,
    atoms: Atoms,
    selection: u32,
    scale: f32,
    /// `NONE` while no tray holds it.
    window: Window,
    menu: Option<Menu>,
    handle: Handle,
}

impl Icon {
    /// Asks the tray to take a new icon window; `false` without a tray.
    fn dock(&mut self) -> Result<bool> {
        let tray = self.conn.get_selection_owner(self.selection)?.reply()?;
        if tray.owner == NONE {
            return Ok(false);
        }
        // The visual the tray wants: with transparency, if it has any.
        let visual = self
            .conn
            .get_property(
                false,
                tray.owner,
                self.atoms._NET_SYSTEM_TRAY_VISUAL,
                AtomEnum::VISUALID,
                0,
                1,
            )?
            .reply()?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or(self.root.root_visual);
        let (visual, depth) = self
            .root
            .allowed_depths
            .iter()
            .find(|d| d.visuals.iter().any(|v| v.visual_id == visual))
            .map_or((self.root.root_visual, self.root.root_depth), |d| {
                (visual, d.depth)
            });
        let colormap = self.conn.generate_id()?;
        self.conn
            .create_colormap(ColormapAlloc::NONE, colormap, self.root.root, visual)?;
        let window = self.conn.generate_id()?;
        self.conn
            .create_window(
                depth,
                window,
                self.root.root,
                0,
                0,
                24,
                24,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &CreateWindowAux::new()
                    .background_pixel(0)
                    .border_pixel(0)
                    .colormap(colormap)
                    .event_mask(
                        EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::BUTTON_PRESS,
                    ),
            )?
            .check()?;
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            self.atoms._NET_WM_NAME,
            self.atoms.UTF8_STRING,
            b"STDGames",
        )?;
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"stdgames-tray\0STDGames\0",
        )?;
        // Protocol version 0, wants to be mapped.
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            self.atoms._XEMBED_INFO,
            self.atoms._XEMBED_INFO,
            &[0, 1],
        )?;
        self.conn
            .send_event(
                false,
                tray.owner,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(
                    32,
                    tray.owner,
                    self.atoms._NET_SYSTEM_TRAY_OPCODE,
                    [CURRENT_TIME, 0, window, 0, 0],
                ),
            )?
            .check()?;
        self.window = window;
        self.handle.docked.store(true, Ordering::SeqCst);
        Ok(true)
    }

    fn run(&mut self) -> Result<()> {
        loop {
            self.conn.flush()?;
            match self.conn.wait_for_event()? {
                Event::Expose(e) if e.window == self.window && e.count == 0 => self.draw(),
                Event::ConfigureNotify(e) if e.window == self.window => self.draw(),
                Event::ReparentNotify(e) if e.window == self.window => {
                    if e.parent == self.root.root {
                        // The tray let go of it without destroying it.
                        self.conn.destroy_window(self.window)?;
                    } else {
                        // The bar shows through. Refused when the depths
                        // differ: the background stays plain then.
                        let _ = self
                            .conn
                            .change_window_attributes(
                                self.window,
                                &ChangeWindowAttributesAux::new().background_pixmap(
                                    x11rb::protocol::xproto::BackPixmap::PARENT_RELATIVE,
                                ),
                            )?
                            .check();
                        self.draw();
                    }
                }
                Event::DestroyNotify(e) if e.window == self.window => {
                    self.window = NONE;
                    self.lost();
                    self.dock()?;
                }
                // A new tray: the bar started again.
                Event::ClientMessage(e)
                    if e.type_ == self.atoms.MANAGER
                        && e.data.as_data32()[1] == self.selection
                        && self.window == NONE =>
                {
                    self.dock()?;
                }
                Event::ButtonPress(e) if self.menu.is_some() => self.menu_press(&e)?,
                Event::ButtonPress(e) if e.event == self.window => match e.detail {
                    1 => self.show_window()?,
                    3 => self.open_menu()?,
                    _ => {}
                },
                Event::ButtonRelease(e) => self.menu_release(e.event_x, e.event_y)?,
                Event::MotionNotify(e) => self.menu_hover(e.event_x, e.event_y)?,
                Event::Expose(e) if self.menu.as_ref().is_some_and(|m| m.window == e.window) => {
                    self.draw_menu()?;
                }
                _ => {}
            }
        }
    }

    /// No tray holds the icon: a hidden window must not stay out of reach.
    /// Not at once, for a bar that only starts again.
    fn lost(&self) {
        self.handle.docked.store(false, Ordering::SeqCst);
        let handle = self.handle.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(5));
            if !handle.docked() {
                on_ui(crate::show_window);
            }
        });
    }

    /// The logo over the bar's background. Errors are the window's end,
    /// which `run` hears of by itself.
    fn draw(&self) {
        let _ = self.try_draw();
    }

    fn try_draw(&self) -> Result<()> {
        let geometry = self.conn.get_geometry(self.window)?.reply()?;
        let (w, h) = (geometry.width, geometry.height);
        self.conn.clear_area(false, self.window, 0, 0, 0, 0)?;
        let under = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.window, 0, 0, w, h, !0)?
            .reply()?;
        let mut data = under.data;
        if data.len() != usize::from(w) * usize::from(h) * 4 {
            return Err("unsupported pixel format".into());
        }
        let side = w.min(h);
        let logo = logo(u32::from(side));
        let (left, top) = ((w - side) / 2, (h - side) / 2);
        for (x, y, pixel) in logo.enumerate_pixels() {
            let at =
                ((y as usize + usize::from(top)) * usize::from(w) + x as usize + usize::from(left))
                    * 4;
            let [r, g, b, a] = pixel.0;
            blend(&mut data[at..at + 4], [r, g, b], a);
        }
        self.put(self.window, geometry.depth, w, h, &data)
    }

    fn put(&self, window: Window, depth: u8, w: u16, h: u16, data: &[u8]) -> Result<()> {
        let gc = self.conn.generate_id()?;
        self.conn.create_gc(gc, window, &CreateGCAux::new())?;
        self.conn.put_image(
            ImageFormat::Z_PIXMAP,
            window,
            gc,
            w,
            h,
            0,
            0,
            0,
            depth,
            data,
        )?;
        self.conn.free_gc(gc)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Shows the launcher's window, and goes to it if it was open elsewhere
    /// (another desktop, under others).
    fn show_window(&self) -> Result<()> {
        on_ui(crate::show_window);
        let windows = self
            .conn
            .get_property(
                false,
                self.root.root,
                self.atoms._NET_CLIENT_LIST,
                AtomEnum::WINDOW,
                0,
                4096,
            )?
            .reply()?;
        for window in windows.value32().into_iter().flatten() {
            let pid = self
                .conn
                .get_property(
                    false,
                    window,
                    self.atoms._NET_WM_PID,
                    AtomEnum::CARDINAL,
                    0,
                    1,
                )?
                .reply();
            // The window may have closed meanwhile.
            let pid = pid
                .ok()
                .and_then(|p| p.value32().and_then(|mut v| v.next()));
            if pid == Some(std::process::id()) {
                self.conn.send_event(
                    false,
                    self.root.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ClientMessageEvent::new(
                        32,
                        window,
                        self.atoms._NET_ACTIVE_WINDOW,
                        // From a pager or the like: the user asked for it.
                        [2, CURRENT_TIME, 0, 0, 0],
                    ),
                )?;
            }
        }
        Ok(())
    }

    fn open_menu(&mut self) -> Result<()> {
        let status = self
            .handle
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let font = FontRef::try_from_slice(include_bytes!("../ui/assets/Inter-Regular.ttf"))?;
        let mut menu = Menu::new(font, rows(&status), self.scale);
        // Under the icon, or over it when the bar is at the bottom, and
        // within the monitor the icon is on.
        let icon = self.conn.get_geometry(self.window)?.reply()?;
        let at = self
            .conn
            .translate_coordinates(self.window, self.root.root, 0, 0)?
            .reply()?;
        let (ix, iy) = (i32::from(at.dst_x), i32::from(at.dst_y));
        let monitors = self.conn.randr_get_monitors(self.root.root, true)?.reply();
        let (mx, my, mw, mh) = monitors
            .ok()
            .into_iter()
            .flat_map(|m| m.monitors)
            .map(|m| {
                (
                    i32::from(m.x),
                    i32::from(m.y),
                    i32::from(m.width),
                    i32::from(m.height),
                )
            })
            .find(|&(x, y, w, h)| ix >= x && ix < x + w && iy >= y && iy < y + h)
            .unwrap_or((
                0,
                0,
                i32::from(self.root.width_in_pixels),
                i32::from(self.root.height_in_pixels),
            ));
        let (w, h) = (i32::from(menu.width), i32::from(menu.height));
        let gap = (10.0 * self.scale) as i32;
        let x = (ix + i32::from(icon.width) / 2 - w / 2)
            .min(mx + mw - w - gap)
            .max(mx + gap);
        let y = if iy < my + mh / 2 {
            iy + i32::from(icon.height) + gap
        } else {
            iy - h - gap
        };
        menu.window = self.conn.generate_id()?;
        self.conn
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                menu.window,
                self.root.root,
                x as i16,
                y as i16,
                menu.width,
                menu.height,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                // Its own place and no frame: not the window manager's.
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(EventMask::EXPOSURE),
            )?
            .check()?;
        self.conn.map_window(menu.window)?.check()?;
        // Every click comes here while it is open: one outside closes it.
        let grab = self
            .conn
            .grab_pointer(
                false,
                menu.window,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                CURRENT_TIME,
            )?
            .reply()?;
        if grab.status != x11rb::protocol::xproto::GrabStatus::SUCCESS {
            self.conn.destroy_window(menu.window)?;
            return Ok(());
        }
        self.menu = Some(menu);
        self.draw_menu()
    }

    fn draw_menu(&self) -> Result<()> {
        let Some(menu) = &self.menu else {
            return Ok(());
        };
        self.put(
            menu.window,
            self.root.root_depth,
            menu.width,
            menu.height,
            &menu.draw(),
        )
    }

    fn close_menu(&mut self) -> Result<()> {
        if let Some(menu) = self.menu.take() {
            self.conn.ungrab_pointer(CURRENT_TIME)?;
            self.conn.destroy_window(menu.window)?;
        }
        Ok(())
    }

    fn menu_press(&mut self, e: &ButtonPressEvent) -> Result<()> {
        if self
            .menu
            .as_ref()
            .is_some_and(|m| !m.contains(e.event_x, e.event_y))
        {
            self.close_menu()?;
        }
        Ok(())
    }

    fn menu_hover(&mut self, x: i16, y: i16) -> Result<()> {
        let Some(menu) = &mut self.menu else {
            return Ok(());
        };
        let hovered = menu.action_at(x, y).map(|(row, _)| row);
        if menu.hovered != hovered {
            menu.hovered = hovered;
            self.draw_menu()?;
        }
        Ok(())
    }

    /// The right click that opened it is released on the icon: nothing.
    fn menu_release(&mut self, x: i16, y: i16) -> Result<()> {
        let Some((_, action)) = self.menu.as_ref().and_then(|m| m.action_at(x, y)) else {
            return Ok(());
        };
        self.close_menu()?;
        match action {
            Action::Show => self.show_window()?,
            Action::Stop => on_ui(crate::actions::stop_game),
            Action::Quit => on_ui(crate::actions::quit),
        }
        Ok(())
    }
}

/// `color` at `alpha` over a BGRA pixel (premultiplied, where it has alpha).
fn blend(under: &mut [u8], [r, g, b]: [u8; 3], alpha: u8) {
    let a = u32::from(alpha);
    for (under, over) in under.iter_mut().zip([b, g, r, 255]) {
        *under = ((u32::from(over) * a + u32::from(*under) * (255 - a) + 127) / 255) as u8;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Show,
    Stop,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
enum Row {
    Item(String, Action),
    /// What goes on.
    Text(String),
    Separator,
}

/// The menu's rows: the same as the other tray's.
fn rows(status: &Status) -> Vec<Row> {
    let mut rows = vec![Row::Item("Show STDGames".into(), Action::Show)];
    let lines = status.lines();
    if !lines.is_empty() {
        rows.push(Row::Separator);
        rows.extend(lines.into_iter().map(Row::Text));
    }
    if let Some(game) = &status.game {
        rows.push(Row::Item(format!("Stop {game}"), Action::Stop));
    }
    rows.push(Row::Separator);
    rows.push(Row::Item(
        match &status.game {
            // Quitting stops the game: said, so it is not a slip.
            Some(game) => format!("Stop {game} and quit"),
            None => "Quit".into(),
        },
        Action::Quit,
    ));
    rows
}

struct Menu {
    window: Window,
    font: FontRef<'static>,
    rows: Vec<Row>,
    hovered: Option<usize>,
    scale: f32,
    width: u16,
    height: u16,
}

impl Menu {
    const PADDING: f32 = 6.0;
    const TEXT_X: f32 = 14.0;
    const FONT: f32 = 16.0;
    const INK: [u8; 3] = [0xe8, 0xec, 0xf8];
    const ACCENT: [u8; 3] = [0x26, 0x70, 0xb0];

    fn new(font: FontRef<'static>, rows: Vec<Row>, scale: f32) -> Self {
        let scaled = font.as_scaled(PxScale::from(Self::FONT * scale));
        let text = rows
            .iter()
            .map(|row| match row {
                Row::Item(text, _) | Row::Text(text) => text
                    .chars()
                    .map(|c| scaled.h_advance(scaled.glyph_id(c)))
                    .sum(),
                Row::Separator => 0.0,
            })
            .fold(0.0, f32::max);
        let width = (text + 2.0 * Self::TEXT_X * scale).clamp(170.0 * scale, 420.0 * scale);
        let height: f32 = rows.iter().map(|r| Self::row_height(r) * scale).sum();
        Self {
            window: NONE,
            font,
            rows,
            hovered: None,
            scale,
            width: width.ceil() as u16,
            height: (height + 2.0 * Self::PADDING * scale).ceil() as u16,
        }
    }

    fn row_height(row: &Row) -> f32 {
        match row {
            Row::Separator => 9.0,
            _ => 30.0,
        }
    }

    /// Each row with its top and height, in pixels.
    fn placed(&self) -> impl Iterator<Item = (usize, &Row, f32, f32)> {
        let mut y = Self::PADDING * self.scale;
        self.rows.iter().enumerate().map(move |(i, row)| {
            let (top, height) = (y, Self::row_height(row) * self.scale);
            y += height;
            (i, row, top, height)
        })
    }

    fn contains(&self, x: i16, y: i16) -> bool {
        (0..i32::from(self.width)).contains(&i32::from(x))
            && (0..i32::from(self.height)).contains(&i32::from(y))
    }

    fn action_at(&self, x: i16, y: i16) -> Option<(usize, Action)> {
        if !self.contains(x, y) {
            return None;
        }
        let y = f32::from(y);
        self.placed().find_map(|(i, row, top, height)| match row {
            Row::Item(_, action) if y >= top && y < top + height => Some((i, *action)),
            _ => None,
        })
    }

    /// Its pixels, BGRA.
    fn draw(&self) -> Vec<u8> {
        let (w, h) = (usize::from(self.width), usize::from(self.height));
        let mut data = [0x1f, 0x10, 0x0b, 0xff].repeat(w * h);
        let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, color, alpha| {
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let at = (y * w + x) * 4;
                    blend(&mut data[at..at + 4], color, alpha);
                }
            }
        };
        for (i, row, top, height) in self.placed() {
            let (y0, y1) = (top as usize, (top + height) as usize);
            if self.hovered == Some(i) {
                fill(0, y0, w, y1, Self::ACCENT, 0xff);
            } else if *row == Row::Separator {
                let middle = usize::midpoint(y0, y1);
                fill(0, middle, w, middle + 1, Self::INK, 0x26);
            }
        }
        fill(0, 0, w, 1, Self::INK, 0x33);
        fill(0, h - 1, w, h, Self::INK, 0x33);
        fill(0, 0, 1, h, Self::INK, 0x33);
        fill(w - 1, 0, w, h, Self::INK, 0x33);

        let font = self.font.as_scaled(PxScale::from(Self::FONT * self.scale));
        for (_, row, top, height) in self.placed() {
            let (text, alpha) = match row {
                Row::Item(text, _) => (text, 1.0),
                Row::Text(text) => (text, 0.6),
                Row::Separator => continue,
            };
            let baseline = top + (height - font.height()) / 2.0 + font.ascent();
            let mut x = Self::TEXT_X * self.scale;
            for c in text.chars() {
                let id = font.glyph_id(c);
                let glyph = id.with_scale_and_position(font.scale(), ab_glyph::point(x, baseline));
                x += font.h_advance(id);
                let Some(outline) = font.outline_glyph(glyph) else {
                    continue;
                };
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, coverage| {
                    let (px, py) = (
                        bounds.min.x as i32 + gx as i32,
                        bounds.min.y as i32 + gy as i32,
                    );
                    if let (Ok(px), Ok(py)) = (usize::try_from(px), usize::try_from(py))
                        && px < w
                        && py < h
                    {
                        let at = (py * w + px) * 4;
                        let alpha = (coverage.clamp(0.0, 1.0) * alpha * 255.0) as u8;
                        blend(&mut data[at..at + 4], Self::INK, alpha);
                    }
                });
            }
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(status: &Status) -> Menu {
        let font = FontRef::try_from_slice(include_bytes!("../ui/assets/Inter-Regular.ttf"))
            .expect("the bundled font");
        Menu::new(font, rows(status), 1.0)
    }

    #[test]
    fn the_menu_acts_where_its_items_are() {
        let idle = menu(&Status::default());
        assert_eq!(idle.action_at(20, 20), Some((0, Action::Show)));
        assert_eq!(idle.action_at(20, 40), None, "the separator");
        assert_eq!(idle.action_at(20, 60), Some((2, Action::Quit)));
        assert_eq!(idle.action_at(-5, 20), None);
        assert_eq!(
            idle.draw().len(),
            usize::from(idle.width) * usize::from(idle.height) * 4
        );
    }

    #[test]
    fn the_menu_says_that_quitting_stops_the_game() {
        let status = Status {
            game: Some("noita".into()),
            ..Status::default()
        };
        assert_eq!(
            rows(&status),
            [
                Row::Item("Show STDGames".into(), Action::Show),
                Row::Separator,
                Row::Text("Running noita".into()),
                Row::Item("Stop noita".into(), Action::Stop),
                Row::Separator,
                Row::Item("Stop noita and quit".into(), Action::Quit),
            ]
        );
    }
}
