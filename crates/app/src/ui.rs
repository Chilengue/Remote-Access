//! Interface. Uma só janela: início, pedido, sessão do técnico ou, no
//! computador remoto, um painel pequeno sempre visível.
use eframe::egui::{self, *};
use ra_core::format_id;
use ra_core::secure::{fingerprint, key_digest};
use ra_core::proto::{self, DirEntry, Input, Perms, Quality};
use remote_access::config::{Config, Entry, Known};
use remote_access::net::{Engine, Event, Online, Phase, Request};
use remote_access::session::{FileState, Patch, Session, SessionEvent, Transfer, MAX_CHAT};
use remote_access::{files, win};
use std::collections::BTreeSet;
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

pub const HOME_SIZE: [f32; 2] = [940.0, 600.0];
/// A janela não encolhe abaixo disto fora de uma sessão.
pub const HOME_MIN: [f32; 2] = [760.0, 500.0];
const HOST_SIZE: [f32; 2] = [340.0, 600.0];
const HOST_SMALL: [f32; 2] = [340.0, 92.0];

const INK: Color32 = Color32::from_rgb(232, 234, 238);
const SOFT: Color32 = Color32::from_rgb(157, 163, 175);
const BG: Color32 = Color32::from_rgb(22, 24, 29);
const PANEL: Color32 = Color32::from_rgb(30, 33, 40);
const FIELD: Color32 = Color32::from_rgb(15, 17, 21);
const HOVER: Color32 = Color32::from_rgb(37, 41, 50);
const GREY: Color32 = Color32::from_rgb(49, 54, 65);
const LINE: Color32 = Color32::from_rgb(52, 57, 68);
/// Azul para texto e ícones; `FILL` é para fundos com letra branca.
const ACCENT: Color32 = Color32::from_rgb(118, 164, 255);
const FILL: Color32 = Color32::from_rgb(45, 106, 230);
const DANGER: Color32 = Color32::from_rgb(196, 48, 54);
const BAD: Color32 = Color32::from_rgb(255, 128, 124);
const LIVE: Color32 = Color32::from_rgb(240, 180, 82);
const GOOD: Color32 = Color32::from_rgb(92, 204, 140);

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Home,
    Security,
    Settings,
    History,
    Help,
}

struct Live {
    s: Arc<Session>,
    tex: Option<TextureHandle>,
    size: [usize; 2],
    cursor: Option<(u16, u16)>,
    chat: Vec<(bool, String)>,
    draft: String,
    panel: bool,
    unread: usize,
    fit: bool,
    full: bool,
    control: bool,
    paused: bool,
    monitor: usize,
    quality: Quality,
    keys: bool,
    held: Vec<proto::Button>,
    at: Option<(u16, u16)>,
    wheel: Vec2,
    small: bool,
    /// Técnico: explorador de ficheiros em vez do ecrã.
    explorer: bool,
    local: Pane,
    remote: Pane,
    /// Técnico: já pediu para explorar e espera resposta.
    asked: bool,
    /// Último aviso do explorador.
    note: Option<String>,
    /// Computador remoto: permissões pedidas pelo técnico.
    ask: Option<Perms>,
    /// Computador remoto: última pasta aberta pelo técnico.
    seen: Option<String>,
}

/// Um lado do explorador.
#[derive(Default)]
struct Pane {
    path: String,
    entries: Vec<DirEntry>,
    error: Option<String>,
    sel: BTreeSet<String>,
    req: u32,
    loading: bool,
    loaded: bool,
}

impl Pane {
    fn child(&self, name: &str) -> String {
        match &self.path {
            p if p.is_empty() => name.into(),
            p if p.ends_with('\\') => format!("{p}{name}"),
            p => format!("{p}\\{name}"),
        }
    }
    fn parent(&self) -> String {
        std::path::Path::new(&self.path).parent().map(|p| p.display().to_string()).unwrap_or_default()
    }
    /// Nome da pasta atual como aparece ao utilizador.
    fn title(&self) -> String {
        if self.path.is_empty() { "Início".into() } else { self.path.clone() }
    }
    fn show(&mut self, path: String, r: Result<Vec<DirEntry>, String>) {
        self.path = path;
        self.sel.clear();
        self.loading = false;
        self.loaded = true;
        match r {
            Ok(v) => (self.entries, self.error) = (v, None),
            Err(e) => (self.entries, self.error) = (Vec::new(), Some(e)),
        }
    }
    fn open_local(&mut self, path: String) {
        let r = files::list(&path);
        self.show(path, r);
    }
    /// Ficheiros escolhidos (as pastas ficam de fora).
    fn chosen(&self) -> Vec<String> {
        self.entries.iter().filter(|e| !e.dir && self.sel.contains(&e.name)).map(|e| self.child(&e.name)).collect()
    }
    fn chosen_dirs(&self) -> usize {
        self.entries.iter().filter(|e| e.dir && self.sel.contains(&e.name)).count()
    }
}

enum PaneAct {
    Open(String),
    /// Duplo clique num ficheiro: enviar para o outro lado.
    Send(String),
}

pub struct App {
    e: Arc<Engine>,
    rx: Receiver<Event>,
    picked: (Sender<PathBuf>, Receiver<PathBuf>),
    page: Page,
    online: Online,
    target: String,
    incoming: Option<(Arc<Request>, Perms)>,
    phase: Option<Phase>,
    live: Option<Live>,
    notice: Option<(String, bool)>,
    copied: f64,
    draft: Config,
    max_mb: String,
    history: Vec<Entry>,
    known: Known,
}

pub fn style(ctx: &Context) {
    ctx.set_theme(Theme::Dark);
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(SystemTheme::Dark));
    // Letra do próprio Windows: integra-se melhor e não pesa no executável.
    let mut f = FontDefinitions::default();
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
    for (name, file) in [("ui", "segoeui.ttf"), ("bold", "seguisb.ttf")] {
        let family = if name == "ui" { FontFamily::Proportional } else { FontFamily::Name(name.into()) };
        let fallback = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let list = f.families.entry(family).or_insert(fallback);
        if let Ok(b) = std::fs::read(dir.join(file)) {
            list.insert(0, name.into());
            f.font_data.insert(name.into(), Arc::new(FontData::from_owned(b)));
        }
    }
    ctx.set_fonts(f);
    ctx.style_mut_of(Theme::Dark, |s| {
        use TextStyle::*;
        for (t, size) in [(Small, 12.0), (Body, 14.5), (Button, 14.5), (Heading, 20.0)] {
            s.text_styles.insert(t, FontId::proportional(size));
        }
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.window_stroke.color = LINE;
        v.extreme_bg_color = FIELD;
        v.override_text_color = None;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = FILL;
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        v.widgets.noninteractive.fg_stroke.color = INK;
        v.widgets.noninteractive.bg_stroke.color = LINE;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(5);
            w.fg_stroke.color = INK;
        }
        v.widgets.inactive.weak_bg_fill = GREY;
        v.widgets.inactive.bg_fill = GREY;
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(62, 68, 82);
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(6);
    });
}

fn bold(t: impl Into<String>, size: f32) -> RichText {
    RichText::new(t).font(FontId::new(size, FontFamily::Name("bold".into()))).color(INK)
}

fn soft(t: impl Into<String>) -> RichText {
    RichText::new(t).color(SOFT).size(13.5)
}

fn solid(t: &str, fill: Color32) -> Button<'static> {
    Button::new(RichText::new(t).color(Color32::WHITE)).fill(fill)
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(PANEL)
        .corner_radius(6)
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Campo de texto com contorno visível, destacado quando está ativo.
fn field(ui: &mut Ui, on: bool, edit: TextEdit) -> Response {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        v.selection.stroke = Stroke::new(1.5_f32, ACCENT);
        v.selection.bg_fill = Color32::from_rgb(38, 79, 160);
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(92, 99, 115));
        ui.add_enabled(on, edit)
    })
    .inner
}

#[derive(Clone, Copy)]
enum Icon {
    Eye,
    Mouse,
    Folder,
    Chat,
    Lock,
    Star(bool),
    Copy,
    Check,
    Screen,
    Help,
    Clock,
    Sliders,
    File,
    Up,
    Home,
    Refresh,
}

/// Ícones em traço, desenhados em código: nítidos em qualquer escala.
fn icon(p: &Painter, c: Pos2, s: f32, i: Icon, col: Color32) {
    let st = Stroke::new((s / 13.0).max(1.2), col);
    let at = |x: f32, y: f32| c + vec2(x, y) * s;
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), st));
    };
    let frame = |x0, y0, x1, y1, r: f32| {
        let q = egui::Rect::from_min_max(at(x0, y0), at(x1, y1));
        p.rect_stroke(q, r * s, st, StrokeKind::Middle);
    };
    match i {
        Icon::Eye => {
            let lid = |k: f32| -> Vec<(f32, f32)> {
                (0..=12).map(|n| n as f32 / 12.0).map(|t| (t - 0.5, k * (t * PI).sin())).collect()
            };
            line(&lid(0.3));
            line(&lid(-0.3));
            p.circle_filled(c, s * 0.13, col);
        }
        Icon::Mouse => {
            frame(-0.28, -0.45, 0.28, 0.45, 0.27);
            line(&[(0.0, -0.28), (0.0, -0.08)]);
        }
        Icon::Folder => line(&[
            (-0.45, 0.35), (-0.45, -0.35), (-0.12, -0.35), (0.0, -0.2), (0.45, -0.2), (0.45, 0.35), (-0.45, 0.35),
        ]),
        Icon::Chat => {
            line(&[
                (-0.45, -0.36), (0.45, -0.36), (0.45, 0.2), (-0.05, 0.2), (-0.25, 0.42), (-0.25, 0.2), (-0.45, 0.2),
                (-0.45, -0.36),
            ]);
        }
        Icon::Lock => {
            p.rect_filled(egui::Rect::from_min_max(at(-0.36, -0.06), at(0.36, 0.46)), 0.06 * s, col);
            let mut v = vec![(-0.23, -0.06)];
            v.extend((0..=10).map(|n| PI * n as f32 / 10.0).map(|a| (-0.23 * a.cos(), -0.2 - 0.25 * a.sin())));
            v.push((0.23, -0.06));
            line(&v);
        }
        Icon::Star(full) => {
            let tip = |n: i32| {
                let a = PI * (n as f32 / 5.0 - 0.5);
                let k = if n % 2 == 0 { 0.5 } else { 0.21 };
                at(k * a.cos(), k * a.sin())
            };
            let v: Vec<Pos2> = (0..10).map(tip).collect();
            if full {
                // A estrela não é convexa: um triângulo do centro a cada lado.
                let mut m = Mesh::default();
                m.colored_vertex(c, col);
                v.iter().for_each(|q| m.colored_vertex(*q, col));
                (0..10).for_each(|n| m.add_triangle(0, n + 1, (n + 1) % 10 + 1));
                p.add(Shape::mesh(m));
            }
            p.add(Shape::closed_line(v, st));
        }
        Icon::Copy => {
            frame(-0.18, -0.18, 0.44, 0.44, 0.08);
            line(&[(-0.2, 0.2), (-0.42, 0.2), (-0.42, -0.42), (0.2, -0.42), (0.2, -0.2)]);
        }
        Icon::Check => line(&[(-0.4, 0.02), (-0.12, 0.32), (0.42, -0.3)]),
        Icon::Screen => {
            frame(-0.5, -0.4, 0.5, 0.25, 0.05);
            line(&[(0.0, 0.25), (0.0, 0.42)]);
            line(&[(-0.2, 0.42), (0.2, 0.42)]);
        }
        Icon::Help => {
            p.circle_stroke(c, 0.46 * s, st);
            p.text(c, Align2::CENTER_CENTER, "?", FontId::proportional(s * 0.72), col);
        }
        Icon::Clock => {
            p.circle_stroke(c, 0.46 * s, st);
            line(&[(0.0, -0.26), (0.0, 0.03), (0.2, 0.14)]);
        }
        Icon::Sliders => {
            for (y, x) in [(-0.32, 0.18), (0.0, -0.2), (0.32, 0.05)] {
                line(&[(-0.46, y), (0.46, y)]);
                p.circle_filled(at(x, y), 0.13 * s, col);
            }
        }
        Icon::File => {
            line(&[(-0.32, -0.45), (0.1, -0.45), (0.34, -0.2), (0.34, 0.45), (-0.32, 0.45), (-0.32, -0.45)]);
            line(&[(0.1, -0.45), (0.1, -0.2), (0.34, -0.2)]);
        }
        Icon::Up => {
            line(&[(0.0, 0.42), (0.0, -0.4)]);
            line(&[(-0.32, -0.08), (0.0, -0.4), (0.32, -0.08)]);
        }
        Icon::Home => {
            line(&[(-0.46, -0.02), (0.0, -0.44), (0.46, -0.02)]);
            line(&[(-0.32, -0.14), (-0.32, 0.42), (0.32, 0.42), (0.32, -0.14)]);
        }
        Icon::Refresh => {
            let v: Vec<(f32, f32)> =
                (0..=14).map(|n| PI * (0.35 + 1.5 * n as f32 / 14.0)).map(|a| (0.4 * a.cos(), 0.4 * a.sin())).collect();
            line(&v);
            let (x, y) = v[v.len() - 1];
            line(&[(x - 0.22, y - 0.02), (x, y), (x + 0.02, y - 0.24)]);
        }
    }
}

fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// Texto numa linha, cortado se não couber.
fn cell(p: &Painter, at: Pos2, a: Align2, t: &str, font: FontId, c: Color32, width: f32) {
    let mut job = text::LayoutJob::simple_singleline(t.into(), font, c);
    job.wrap = text::TextWrapping::truncate_at_width(width);
    let g = p.layout_job(job);
    p.galley(a.anchor_size(at, g.size()).min, g, c);
}

/// Botão só com ícone; `name` aparece ao passar o rato e nos leitores de ecrã.
fn icon_button(ui: &mut Ui, i: Icon, name: &str, col: Color32) -> Response {
    let (q, r) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(q, 4.0, GREY);
    }
    icon(ui.painter(), q.center(), 16.0, i, col);
    r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
    r.on_hover_text(name)
}

/// Interruptor desenhado à direita de `q`.
fn knob(p: &Painter, q: egui::Rect, k: f32, enabled: bool) {
    let s = egui::Rect::from_center_size(q.right_center() - vec2(18.0, 0.0), vec2(34.0, 18.0));
    let fade = if enabled { 1.0 } else { 0.45 };
    p.rect_filled(s, 9.0, Color32::from_rgb(84, 91, 106).lerp_to_gamma(FILL, k).gamma_multiply(fade));
    let x = egui::lerp(s.left() + 9.0..=s.right() - 9.0, k);
    p.circle_filled(pos2(x, s.center().y), 6.5, Color32::WHITE.gamma_multiply(fade));
}

/// Linha com ícone, nome e interruptor. Toda a linha responde ao clique.
fn switch(ui: &mut Ui, on: &mut bool, enabled: bool, i: Option<Icon>, name: &str, height: f32) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (q, mut r) = ui.allocate_exact_size(vec2(ui.available_width(), height), sense);
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    let k = ui.ctx().animate_bool_with_time(r.id, *on, 0.1);
    let p = ui.painter();
    if (r.hovered() || r.has_focus()) && enabled {
        p.rect_filled(q.expand2(vec2(6.0, 0.0)), 4.0, HOVER);
    }
    let ink = if enabled || *on { INK } else { SOFT };
    let mut x = q.left();
    if let Some(i) = i {
        icon(p, pos2(x + 9.0, q.center().y), 16.0, i, SOFT);
        x += 28.0;
    }
    cell(p, pos2(x, q.center().y), Align2::LEFT_CENTER, name, FontId::proportional(14.0), ink, q.right() - 46.0 - x);
    knob(p, q, k, enabled);
    let value = *on;
    r.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, value, name));
    r
}

/// As permissões, iguais no pedido e durante a sessão. `want` é o que foi pedido.
fn permissions(ui: &mut Ui, p: &mut Perms, want: Perms, live: bool, height: f32) {
    switch(ui, &mut p.view, live, Some(Icon::Eye), "Ver o ecrã", height);
    let see = p.view;
    switch(ui, &mut p.control, want.control && see, Some(Icon::Mouse), "Controlar rato e teclado", height);
    switch(ui, &mut p.clipboard, want.clipboard, Some(Icon::Copy), "Copiar e colar texto", height)
        .on_hover_text("O texto que copiar durante a sessão fica disponível no outro computador.");
    switch(ui, &mut p.files, want.files, Some(Icon::File), "Enviar e receber ficheiros", height)
        .on_hover_text("Cada ficheiro que lhe enviarem tem de ser aceite por si.");
    switch(ui, &mut p.browse, want.browse && p.files, Some(Icon::Folder), "Explorar os meus ficheiros", height)
        .on_hover_text("Ver as suas pastas, levar e deixar ficheiros sem perguntar a cada um. Fica tudo na lista do painel.");
    switch(ui, &mut p.chat, want.chat, Some(Icon::Chat), "Trocar mensagens", height);
    if !p.view {
        p.control = false;
    }
    if !p.files {
        p.browse = false;
    }
}

/// Linha de definições: nome à esquerda, conteúdo à direita.
fn row(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 42.0), Layout::left_to_right(Align::Center), |ui| {
        ui.label(name);
        ui.with_layout(Layout::right_to_left(Align::Center), add);
    });
}

fn title(ui: &mut Ui, t: &str) {
    ui.label(bold(t, 18.0));
    ui.add_space(6.0);
}

/// Cabeçalho de uma tabela: (texto, posição relativa, alinhamento).
fn header(ui: &mut Ui, cols: &[(&str, f32, Align2)]) {
    let (q, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let p = ui.painter();
    for (t, x, a) in cols {
        p.text(pos2(q.left() + x, q.center().y), *a, t, FontId::proportional(12.5), SOFT);
    }
    p.hline(q.x_range(), q.bottom(), Stroke::new(1.0_f32, LINE));
}

fn dot(ui: &mut Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.5, c);
}

fn bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.0} KB", n as f64 / 1024.0),
        1_048_576..=1_073_741_823 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", n as f64 / 1_073_741_824.0),
    }
}

fn duration(s: u64) -> String {
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

fn quality_name(q: Quality) -> &'static str {
    match q {
        Quality::Best => "Qualidade",
        Quality::Balanced => "Equilíbrio",
        Quality::Fast => "Velocidade",
    }
}

fn quality_box(ui: &mut Ui, id: &str, q: &mut Quality) -> bool {
    let old = *q;
    ComboBox::from_id_salt(id).selected_text(quality_name(*q)).show_ui(ui, |ui| {
        for v in [Quality::Best, Quality::Balanced, Quality::Fast] {
            ui.selectable_value(q, v, quality_name(v));
        }
    });
    old != *q
}

impl App {
    pub fn new(e: Arc<Engine>, rx: Receiver<Event>) -> App {
        let draft = e.config();
        App {
            rx,
            picked: channel(),
            page: Page::Home,
            online: Online::LanOnly,
            target: String::new(),
            incoming: None,
            phase: None,
            live: None,
            notice: None,
            copied: -10.0,
            max_mb: draft.max_file_mb.to_string(),
            draft,
            history: e.store.history(),
            known: e.store.known(),
            e,
        }
    }

    fn events(&mut self, ctx: &Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Online(o) => self.online = o,
                Event::Incoming(r) => {
                    self.notice = None;
                    // Explorar os ficheiros só se a pessoa o ligar.
                    self.incoming = Some((r.clone(), Perms { browse: false, ..r.want }));
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
                    ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Critical));
                }
                Event::IncomingGone => {
                    if self.incoming.take().is_some() {
                        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
                    }
                }
                Event::Phase(p) => self.phase = Some(p),
                Event::Failed(m) => {
                    self.phase = None;
                    self.notice = Some((m, true));
                }
                Event::Started(s) => self.begin(ctx, s),
                Event::Session(e) => self.session_event(ctx, e),
            }
        }
        while let Ok(p) = self.picked.1.try_recv() {
            self.offer(&p);
        }
    }

    fn begin(&mut self, ctx: &Context, s: Arc<Session>) {
        self.incoming = None;
        self.phase = None;
        self.notice = None;
        self.page = Page::Home;
        let host = s.info.host;
        self.live = Some(Live {
            quality: self.e.config().quality,
            control: !host && s.perms().control,
            s,
            tex: None,
            size: [0, 0],
            cursor: None,
            chat: Vec::new(),
            draft: String::new(),
            panel: false,
            unread: 0,
            fit: true,
            full: false,
            paused: false,
            monitor: 0,
            keys: false,
            held: Vec::new(),
            at: None,
            wheel: Vec2::ZERO,
            small: false,
            explorer: false,
            local: Pane::default(),
            remote: Pane::default(),
            asked: false,
            note: None,
            ask: None,
            seen: None,
        });
        if host {
            // Aviso permanente: por cima de tudo e sem botão de minimizar.
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
            ctx.send_viewport_cmd(ViewportCommand::EnableButtons { close: true, minimized: false, maximize: false });
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(HOST_SMALL.into()));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(HOST_SIZE.into()));
        } else {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(1180.0, 740.0)));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
    }

    fn session_event(&mut self, ctx: &Context, e: SessionEvent) {
        let Some(l) = &mut self.live else { return };
        match e {
            SessionEvent::Frame { seq, w, h, patches } => {
                l.draw(ctx, w as usize, h as usize, patches);
                l.s.ack_frame(seq);
            }
            SessionEvent::Cursor(c) => l.cursor = c,
            SessionEvent::Chat(t) => {
                l.chat.push((false, t));
                if l.chat.len() > 500 {
                    l.chat.remove(0);
                }
                if l.small {
                    l.small = false;
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(HOST_SIZE.into()));
                }
                if !l.panel {
                    l.unread += 1;
                }
            }
            SessionEvent::Changed => {
                let p = l.s.perms();
                if !l.s.info.host && !p.view {
                    l.tex = None;
                }
                if !l.s.info.host && !p.browse {
                    l.remote = Pane::default();
                }
                if p.browse {
                    l.asked = false;
                }
                // Um ficheiro à espera de resposta tem de se ver.
                let waiting = l.s.transfers().iter().any(|t| !t.1.outgoing && t.1.state == FileState::Offered);
                if waiting && l.s.info.host && l.small {
                    l.small = false;
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(HOST_SIZE.into()));
                }
            }
            SessionEvent::Dir { req, path, entries, error } => {
                if req == l.remote.req {
                    l.remote.show(path, error.map_or(Ok(entries), Err));
                }
            }
            SessionEvent::Asked(p) => {
                l.ask = Some(p);
                if l.small {
                    l.small = false;
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(HOST_SIZE.into()));
                }
                ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Informational));
            }
            SessionEvent::Browsed(p) => l.seen = Some(if p.is_empty() { "Início".into() } else { p }),
            SessionEvent::Ended(m) => {
                win::capture_keys(None);
                self.live = None;
                self.history = self.e.store.history();
                self.notice = Some((m, false));
                for c in [
                    ViewportCommand::Fullscreen(false),
                    ViewportCommand::Maximized(false),
                    ViewportCommand::WindowLevel(WindowLevel::Normal),
                    ViewportCommand::EnableButtons { close: true, minimized: true, maximize: true },
                    ViewportCommand::MinInnerSize(HOME_MIN.into()),
                    ViewportCommand::InnerSize(HOME_SIZE.into()),
                ] {
                    ctx.send_viewport_cmd(c);
                }
            }
        }
    }

    fn offer(&mut self, p: &std::path::Path) {
        if let Some(l) = &mut self.live {
            l.send_file(p);
        }
    }

    fn open(&mut self, p: Page) {
        if self.page != p {
            self.page = p;
            self.notice = None;
            self.history = self.e.store.history();
            self.known = self.e.store.known();
        }
    }

    /// Coluna fixa: este computador (quem me pode aceder) e as páginas.
    fn nav(&mut self, ctx: &Context) {
        let f = Frame::new().fill(PANEL).inner_margin(Margin::symmetric(18, 18));
        SidePanel::left("nav").exact_width(264.0).resizable(false).frame(f).show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(soft("O seu ID"));
            let id = format_id(self.e.id());
            ui.horizontal(|ui| {
                ui.add(Label::new(bold(&id, 29.0)).selectable(true));
                let copied = ui.input(|i| i.time) - self.copied < 1.5;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (i, t, c) = if copied { (Icon::Check, "Copiado", GOOD) } else { (Icon::Copy, "Copiar ID", SOFT) };
                    if icon_button(ui, i, t, c).clicked() {
                        ui.ctx().copy_text(id.clone());
                        self.copied = ui.input(|i| i.time);
                        ui.ctx().request_repaint_after(Duration::from_millis(1600));
                    }
                });
            });
            ui.add(Label::new(RichText::new(self.e.config().name).size(13.5)).truncate());
            let (c, t, more) = match self.online {
                Online::LanOnly => (LIVE, "Só na rede local", "Para usar pela Internet, indique um servidor nas Definições."),
                Online::Connecting => (LIVE, "A ligar ao servidor…", "A tentar contactar o servidor."),
                Online::Yes => (GOOD, "Disponível pela Internet", "Ligado ao servidor."),
                Online::Denied => (BAD, "Recusado pelo servidor", "O servidor recusou este ID."),
                Online::Untrusted => (BAD, "Servidor não confirmado", "A identidade do servidor mudou. Veja Segurança."),
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                dot(ui, c);
                ui.label(soft(t)).on_hover_text(more);
            });
            ui.add_space(10.0);
            let mut on = self.e.config().accept_requests;
            let r = switch(ui, &mut on, true, None, "Permitir que me acedam", 34.0);
            if r.on_hover_text("Cada pedido precisa sempre da sua autorização. Desligado, são recusados sem aviso.").changed() {
                let mut c = self.e.config();
                c.accept_requests = on;
                self.store(c);
            }
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);
            for (p, i, t) in [
                (Page::Home, Icon::Screen, "Computadores"),
                (Page::History, Icon::Clock, "Histórico"),
                (Page::Security, Icon::Lock, "Segurança"),
                (Page::Settings, Icon::Sliders, "Definições"),
                (Page::Help, Icon::Help, "Ajuda"),
            ] {
                let (q, r) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                let on = self.page == p;
                if on || r.hovered() || r.has_focus() {
                    ui.painter().rect_filled(q.expand2(vec2(8.0, 0.0)), 4.0, if on { GREY } else { HOVER });
                }
                let (a, b) = if on { (ACCENT, INK) } else { (SOFT, Color32::from_rgb(205, 209, 217)) };
                icon(ui.painter(), q.left_center() + vec2(10.0, 0.0), 16.0, i, a);
                ui.painter().text(q.left_center() + vec2(32.0, 0.0), Align2::LEFT_CENTER, t, FontId::proportional(14.0), b);
                r.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, t));
                if r.clicked() {
                    self.open(p);
                }
            }
            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.label(soft(concat!("Versão ", env!("CARGO_PKG_VERSION"))));
            });
        });
    }

    /// Guarda uma alteração feita fora das Definições, sem perder o rascunho delas.
    fn store(&mut self, c: Config) {
        self.draft.favorites = c.favorites.clone();
        self.draft.accept_requests = c.accept_requests;
        if self.e.set_config(c).is_err() {
            self.notice = Some(("Não foi possível guardar a alteração.".into(), true));
        }
    }

    // ---------- ecrã inicial ----------

    fn home(&mut self, ui: &mut Ui) {
        title(ui, "Aceder a outro computador");
        let waiting = self.phase.is_some();
        ui.horizontal(|ui| {
            let id = Id::new("id-remoto");
            let edit = TextEdit::singleline(&mut self.target)
                .id(id)
                .hint_text("ID ou endereço do computador")
                .font(FontId::proportional(18.0))
                .margin(vec2(14.0, 9.0))
                .char_limit(120)
                .desired_width(ui.available_width() - 128.0 - 28.0);
            let r = field(ui, !waiting, edit);
            if r.changed() {
                self.group_digits(ui.ctx(), id);
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let size = [120.0, 43.0];
            if waiting {
                if ui.add_sized(size, Button::new("Cancelar")).clicked() {
                    self.e.cancel();
                    self.phase = None;
                }
            } else if ui.add_sized(size, solid("Ligar", FILL)).clicked() || enter {
                self.request();
            }
        });
        self.progress(ui);
        ui.add_space(18.0);
        self.desks(ui);
    }

    /// Estado do pedido, sempre no mesmo sítio por baixo do campo.
    fn progress(&mut self, ui: &mut Ui) {
        let Some(phase) = &self.phase else {
            match &self.notice {
                Some((m, bad)) => ui.label(RichText::new(m).color(if *bad { BAD } else { INK })),
                None => ui.label(soft("A outra pessoa recebe o pedido e decide o que autoriza.")),
            };
            return;
        };
        if let Phase::Waiting { code } = phase {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(16.0).color(ACCENT));
                    ui.label("À espera de autorização. Código de verificação:");
                    ui.label(bold(code, 22.0));
                });
                ui.label(soft("Confirme com a outra pessoa que o código é igual no ecrã dela."));
            });
        } else {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(14.0).color(ACCENT));
                ui.label(if *phase == Phase::Searching { "A procurar o computador…" } else { "A criar a ligação cifrada…" });
            });
        }
    }

    /// Mostra o ID em grupos de três enquanto se escreve.
    fn group_digits(&mut self, ctx: &Context, field: Id) {
        if !self.target.chars().all(|c| c.is_ascii_digit() || c == ' ') {
            return;
        }
        let d: Vec<char> = self.target.chars().filter(|c| *c != ' ').take(9).collect();
        let t = d.chunks(3).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ");
        if t == self.target {
            return;
        }
        // O cursor fica depois do mesmo algarismo em que estava.
        if let Some(mut s) = TextEdit::load_state(ctx, field) {
            if let Some(r) = s.cursor.char_range() {
                let before = self.target.chars().take(r.primary.index).filter(|c| *c != ' ').count().min(d.len());
                let at = before + before.saturating_sub(1) / 3;
                s.cursor.set_char_range(Some(text::CCursorRange::one(text::CCursor::new(at))));
                s.store(ctx, field);
            }
        }
        self.target = t;
    }

    /// Computadores a que já acedi, com os favoritos primeiro.
    fn desks(&mut self, ui: &mut Ui) {
        let fav = self.e.config().favorites;
        let mut list: Vec<(u32, String, String)> = fav.iter().map(|(id, n)| (*id, n.clone(), String::new())).collect();
        for h in self.history.iter().filter(|h| !h.hosted) {
            if let Some(l) = list.iter_mut().find(|l| l.0 == h.peer) {
                if l.2.is_empty() {
                    l.2 = h.when.clone();
                }
            } else {
                list.push((h.peer, h.name.clone(), h.when.clone()));
            }
        }
        ui.label(bold("Computadores", 15.0));
        let w = ui.available_width();
        let (ids, last, end) = (w * 0.44, w * 0.64, w - 8.0);
        if list.is_empty() {
            ui.add_space(6.0);
            ui.label(soft("Ainda não acedeu a nenhum computador. Os que usar ficam guardados aqui."));
            return;
        }
        header(
            ui,
            &[("Nome", 40.0, Align2::LEFT_CENTER), ("ID", ids, Align2::LEFT_CENTER), ("Última sessão", last, Align2::LEFT_CENTER)],
        );
        let (mut call, mut star) = (None, None);
        let free = self.phase.is_none();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (id, name, when) in &list {
                let (q, all) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                let p = ui.painter().clone();
                if all.contains_pointer() {
                    p.rect_filled(q, 4.0, HOVER);
                }
                let shown = if name.is_empty() { "Sem nome" } else { name };
                let y = q.center().y;
                let font = FontId::proportional(14.0);
                cell(&p, pos2(q.left() + 40.0, y), Align2::LEFT_CENTER, shown, semi(14.0), INK, ids - 52.0);
                cell(&p, pos2(q.left() + ids, y), Align2::LEFT_CENTER, &format_id(*id), font.clone(), INK, 120.0);
                cell(&p, pos2(q.left() + last, y), Align2::LEFT_CENTER, when, font, SOFT, end - last - 84.0);
                p.hline(q.x_range(), q.bottom(), Stroke::new(1.0_f32, LINE.gamma_multiply(0.6)));

                let on = fav.iter().any(|f| f.0 == *id);
                let at = egui::Rect::from_center_size(pos2(q.left() + 18.0, y), vec2(28.0, 28.0));
                let r = ui.interact(at, Id::new(("estrela", id)), Sense::click());
                let hot = on || r.hovered() || r.has_focus();
                icon(&p, at.center(), 15.0, Icon::Star(on), if hot { LIVE } else { Color32::from_rgb(104, 111, 126) });
                let t = if on { "Retirar dos favoritos" } else { "Juntar aos favoritos" };
                r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("{t}: {shown}")));
                if r.on_hover_text(t).clicked() {
                    star = Some((*id, name.clone()));
                }

                let at = egui::Rect::from_min_size(pos2(q.left() + end - 72.0, y - 15.0), vec2(72.0, 30.0));
                let r = ui.add_enabled_ui(free, |ui| ui.put(at, Button::new("Ligar"))).inner;
                r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, free, format!("Ligar a {shown}")));
                if r.clicked() {
                    call = Some(*id);
                }
            }
        });
        if let Some((id, name)) = star {
            let mut c = self.e.config();
            let n = c.favorites.len();
            c.favorites.retain(|f| f.0 != id);
            if c.favorites.len() == n {
                c.favorites.push((id, name));
            }
            self.store(c);
        }
        if let Some(id) = call {
            self.target = format_id(id);
            self.request();
        }
    }

    fn security(&mut self, ui: &mut Ui) {
        let mine = fingerprint(&key_digest(&self.e.me.public));
        let code = |ui: &mut Ui, t: String| {
            ui.add(Label::new(RichText::new(t).monospace().size(15.0)).selectable(true));
        };
        let mut result = None;
        title(ui, "Segurança");
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if let Some(new) = self.e.changed_server() {
                card(ui, |ui| {
                    ui.label(bold("A identidade do servidor mudou", 17.0).color(BAD));
                    ui.label(
                        "Pode ser um servidor reinstalado ou alguém a fazer-se passar por ele. \
                         Pergunte a quem o gere se a impressão digital é esta:",
                    );
                    code(ui, new);
                    if ui.add(solid("Confirmei, confiar nesta chave", DANGER)).clicked() {
                        result = Some((self.e.trust_changed_server(), "Nova chave do servidor guardada."));
                    }
                });
                ui.add_space(4.0);
            }
            card(ui, |ui| {
                ui.label(bold("Este computador", 17.0));
                ui.label("Impressão digital da chave");
                code(ui, mine.clone());
                if ui.button("Copiar impressão digital").clicked() {
                    ui.ctx().copy_text(mine.clone());
                }
                ui.label(soft(
                    "A chave privada fica neste computador, cifrada pelo Windows para a sua conta. \
                     O ID é calculado a partir da chave pública.",
                ));
            });
            ui.add_space(4.0);
            card(ui, |ui| {
                ui.label(bold("Como a sessão é protegida", 17.0));
                for (t, b) in [
                    (
                        "Cifra de ponta a ponta",
                        "Protocolo Noise XX com X25519, ChaCha20-Poly1305 e BLAKE2s. Cada sessão usa chaves novas.",
                    ),
                    (
                        "Código de verificação",
                        "Seis algarismos iguais nos dois ecrãs mostram que não há ninguém pelo meio.",
                    ),
                    (
                        "Chaves memorizadas",
                        "Se a chave de um computador ou servidor conhecido mudar, a ligação é recusada.",
                    ),
                    (
                        "Autorização obrigatória",
                        "Nada começa sem alguém aceitar, e as permissões podem ser retiradas a qualquer momento.",
                    ),
                ] {
                    ui.add_space(2.0);
                    ui.label(bold(t, 14.5));
                    ui.label(soft(b));
                }
            });
            ui.add_space(4.0);
            card(ui, |ui| {
                let k = &self.known;
                ui.label(bold("Chaves conhecidas", 17.0));
                let server = self.e.config().server;
                if let Some(d) = k.servers.get(&server) {
                    ui.label(format!("Servidor {server}"));
                    code(ui, fingerprint(d));
                }
                ui.label(match k.peers.len() {
                    0 => "Nenhum computador memorizado.".into(),
                    1 => "1 computador memorizado.".into(),
                    n => format!("{n} computadores memorizados."),
                });
                if !k.peers.is_empty() && ui.button("Esquecer computadores").clicked() {
                    result = Some((self.e.store.forget_peers(), "Os computadores memorizados foram esquecidos."));
                }
            });
        });
        if let Some((r, ok)) = result {
            self.known = self.e.store.known();
            self.notice = Some(match r {
                Ok(()) => (ok.into(), false),
                Err(_) => ("Não foi possível guardar a alteração.".into(), true),
            });
        }
    }

    fn request(&mut self) {
        let t = self.target.trim().to_string();
        // Só algarismos: tem de ser um ID completo. Com letras ou pontos é um endereço.
        let digits = t.chars().all(|c| c.is_ascii_digit() || c.is_whitespace());
        if t.is_empty() || (digits && ra_core::parse_id(&t).is_none()) {
            self.notice = Some(("O ID tem 9 algarismos, por exemplo 123 456 789.".into(), true));
            return;
        }
        self.notice = None;
        self.phase = Some(Phase::Searching);
        self.e.connect(&t);
    }

    fn consent(&mut self, ui: &mut Ui) {
        let Some((r, mut p)) = self.incoming.clone() else { return };
        let mut answer = None;
        title(ui, "Pedido de acesso a este computador");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    let w = ui.available_width() - 170.0;
                    ui.set_max_width(w);
                    ui.add(Label::new(bold(if r.name.is_empty() { "Sem nome" } else { &r.name }, 17.0)).truncate());
                    ui.label(format!("ID {}", format_id(r.id)));
                    ui.add(Label::new(if r.known {
                        RichText::new("Já teve uma sessão com este computador").color(GOOD)
                    } else {
                        RichText::new("Computador desconhecido. O nome é escolhido por quem pede.").color(LIVE)
                    }));
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.vertical(|ui| {
                        ui.label(soft("Código de verificação"));
                        ui.label(bold(&r.code, 30.0)).on_hover_text(format!("Impressão digital\n{}", r.fingerprint));
                    });
                });
            });
        });
        ui.label(soft("Confirme por telefone que a outra pessoa vê o mesmo código. Se for diferente, recuse."));
        ui.add_space(8.0);
        ui.label(bold("Autorizar", 15.0));
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            permissions(ui, &mut p, r.want, false, 36.0);
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(soft(format!("Expira em {} s", r.seconds_left())));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_sized([130.0, 40.0], solid("Aceitar", FILL)).clicked() {
                    answer = Some(Some(Perms { view: true, ..p }));
                }
                if ui.add_sized([130.0, 40.0], Button::new("Recusar")).clicked() {
                    answer = Some(None);
                }
            });
        });
        if let Some(i) = &mut self.incoming {
            i.1 = p;
        }
        if let Some(a) = answer {
            r.answer(a);
            if a.is_none() {
                self.incoming = None;
                ui.ctx().send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
            }
        }
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    fn settings(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let edit = |t| TextEdit::singleline(t).margin(vec2(10.0, 6.0));
            title(ui, "Definições");
            card(ui, |ui| {
                row(ui, "Nome deste computador", |ui| {
                    field(ui, true, edit(&mut self.draft.name).char_limit(40).desired_width(240.0));
                });
                row(ui, "Qualidade de imagem", |ui| {
                    quality_box(ui, "q-cfg", &mut self.draft.quality);
                });
                row(ui, "Tamanho máximo por ficheiro (MB)", |ui| {
                    field(ui, true, edit(&mut self.max_mb).char_limit(7).desired_width(80.0));
                });
                row(ui, "Servidor de ligação", |ui| {
                    let e = edit(&mut self.draft.server).hint_text("Nenhum").char_limit(200).desired_width(240.0);
                    field(ui, true, e);
                });
                ui.label(soft("O servidor é necessário para usar pela Internet. Os dois computadores têm de indicar o mesmo."));
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_sized([120.0, 38.0], solid("Guardar", FILL)).clicked() {
                    self.save();
                }
                if let Some((m, bad)) = &self.notice {
                    ui.label(RichText::new(m).color(if *bad { BAD } else { GOOD }));
                }
            });
        });
    }

    fn save(&mut self) {
        self.draft.name = proto::clean_text(&self.draft.name, 40);
        self.draft.server = self.draft.server.trim().to_string();
        self.notice = Some(match self.max_mb.trim().parse::<u64>() {
            Ok(n) if n > 0 => {
                self.draft.max_file_mb = n;
                match self.e.set_config(self.draft.clone()) {
                    Ok(()) => ("Guardado.".into(), false),
                    Err(_) => ("Não foi possível guardar.".into(), true),
                }
            }
            _ => ("Indique o tamanho máximo em MB, por exemplo 2048.".into(), true),
        });
    }

    fn history(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(bold("Histórico", 18.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.history.is_empty() && ui.button("Apagar").clicked() {
                    self.e.store.clear_history();
                    self.history.clear();
                }
            });
        });
        ui.add_space(6.0);
        let w = ui.available_width();
        let x = [8.0, w * 0.30, w * 0.48, w * 0.70, w - 8.0];
        let l = Align2::LEFT_CENTER;
        header(
            ui,
            &[("Computador", x[0], l), ("ID", x[1], l), ("Sentido", x[2], l), ("Data", x[3], l), ("Duração", x[4], Align2::RIGHT_CENTER)],
        );
        if self.history.is_empty() {
            ui.add_space(8.0);
            ui.label(soft("Ainda não há sessões."));
            return;
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for h in &self.history {
                let (q, r) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
                let p = ui.painter();
                if r.hovered() {
                    p.rect_filled(q, 4.0, HOVER);
                }
                let put = |n: usize, t: &str, f: FontId, c: Color32| {
                    let a = if n == 4 { Align2::RIGHT_CENTER } else { Align2::LEFT_CENTER };
                    let width = if n == 4 { 90.0 } else { x[n + 1] - x[n] - 10.0 };
                    cell(p, pos2(q.left() + x[n], q.center().y), a, t, f, c, width);
                };
                let f = FontId::proportional(14.0);
                put(0, if h.name.is_empty() { "Sem nome" } else { &h.name }, semi(14.0), INK);
                put(1, &format_id(h.peer), f.clone(), INK);
                put(2, if h.hosted { "Acedeu a este" } else { "Acedi eu" }, f.clone(), SOFT);
                put(3, &h.when, f.clone(), SOFT);
                put(4, &duration(h.seconds), f, SOFT);
                p.hline(q.x_range(), q.bottom(), Stroke::new(1.0_f32, LINE.gamma_multiply(0.6)));
                r.on_hover_text(&h.result);
            }
        });
    }

    fn help(&mut self, ui: &mut Ui) {
        title(ui, "Ajuda");
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            card(ui, |ui| {
                for (t, b) in [
                    ("Deixar alguém aceder a este computador", "Diga-lhe o seu ID. Quando o pedido aparecer, confirme o código por telefone e escolha o que autoriza."),
                    ("Aceder a outro computador", "Escreva o ID dele em Computadores e carregue em Ligar. A outra pessoa tem de aceitar."),
                    ("Ficheiros", "Na sessão, carregue em Ficheiros: à esquerda está este computador e à direita o outro. Escolha ficheiros e carregue em Enviar ou Receber, ou arraste-os para a janela. Para ver as pastas do outro computador, a pessoa tem de ligar Explorar os meus ficheiros; sem isso, aceita cada ficheiro que lhe enviar."),
                    ("Copiar e colar", "Durante a sessão, o texto copiado num computador pode ser colado no outro. Conteúdo marcado como secreto por gestores de palavras-passe não é enviado."),
                    ("Pela Internet", "Os dois computadores têm de usar o mesmo servidor de ligação, indicado nas Definições. Na mesma rede não é preciso servidor."),
                    ("Se não ligar", "Permita o Remote Access na firewall do Windows em redes privadas. O Windows não deixa controlar janelas de administrador."),
                    ("Privacidade", "A sessão é cifrada entre os dois computadores. Neste computador só ficam guardados o nome, o ID e a chave pública dos computadores, e a data, a duração e o resultado das sessões. Pode apagá-los no Histórico e na Segurança."),
                ] {
                    ui.add_space(4.0);
                    ui.label(bold(t, 14.5));
                    ui.label(b);
                }
                ui.add_space(6.0);
                if ui.button("Copiar informação técnica").clicked() {
                    ui.ctx().copy_text(format!("Remote Access {}\n{}", env!("CARGO_PKG_VERSION"), win::os_name()));
                }
            });
        });
    }

    fn pick(&self) {
        let (tx, ctx) = (self.picked.0.clone(), CTX.get().cloned());
        std::thread::spawn(move || {
            for p in rfd::FileDialog::new().set_title("Escolher ficheiros a enviar").pick_files().unwrap_or_default() {
                let _ = tx.send(p);
            }
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }

    // ---------- computador remoto ----------

    fn hosting(&mut self, ui: &mut Ui) {
        let mut pick = false;
        let Some(l) = &mut self.live else { return };
        let s = l.s.clone();
        let p = s.perms();
        let name = if s.info.peer_name.is_empty() { "Sem nome" } else { &s.info.peer_name };
        ui.horizontal(|ui| {
            dot(ui, if p.view { BAD } else { SOFT });
            let state = match (p.view, p.control) {
                (true, true) => "está a ver e a controlar",
                (true, false) => "está a ver o seu ecrã",
                _ => "está ligado, sem ver o ecrã",
            };
            ui.add(Label::new(bold(format!("{name} {state}"), 14.5)).truncate())
                .on_hover_text(format!("ID {}", format_id(s.info.peer_id)));
        });
        ui.horizontal(|ui| {
            if ui.add_sized([130.0, 34.0], solid("Terminar", DANGER)).clicked() {
                s.end("Terminou a sessão.");
            }
            if ui.add_sized([76.0, 34.0], Button::new(if l.small { "Mais" } else { "Menos" })).clicked() {
                l.small = !l.small;
                let size = if l.small { HOST_SMALL } else { HOST_SIZE };
                ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(size.into()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(soft(duration(s.started.elapsed().as_secs())));
            });
        });
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        if l.small {
            return;
        }
        let mut n = p;
        if let Some(a) = l.ask {
            ui.add_space(4.0);
            alert(ui, |ui| {
                ui.label(bold(format!("{name} pede autorização para:"), 14.5));
                for t in asked_names(a) {
                    ui.label(format!("•  {t}"));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add_sized([110.0, 32.0], solid("Permitir", FILL)).clicked() {
                        n = merge(n, a);
                        l.ask = None;
                    }
                    if ui.add_sized([90.0, 32.0], Button::new("Recusar")).clicked() {
                        l.ask = None;
                    }
                });
            });
        }
        for (id, t) in s.transfers() {
            if t.outgoing || t.state != FileState::Offered {
                continue;
            }
            ui.add_space(4.0);
            alert(ui, |ui| {
                ui.label(bold(format!("{name} quer enviar-lhe um ficheiro"), 14.5));
                ui.add(Label::new(format!("{}  ·  {}", t.name, bytes(t.size))).truncate()).on_hover_text(&t.name);
                ui.label(soft("Fica guardado em Transferências › Remote Access."));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add_sized([110.0, 32.0], solid("Aceitar", FILL)).clicked() {
                        if let Err(m) = s.accept_file(id) {
                            l.chat.push((false, format!("[aviso] {m}")));
                        }
                    }
                    if ui.add_sized([90.0, 32.0], Button::new("Recusar")).clicked() {
                        s.cancel_file(id);
                    }
                });
            });
        }
        ui.add_space(2.0);
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            permissions(ui, &mut n, Perms::ALL, true, 31.0);
            if let Some(seen) = l.seen.as_ref().filter(|_| n.browse) {
                ui.add_space(4.0);
                ui.add(Label::new(soft(format!("Última pasta aberta: {seen}"))).truncate()).on_hover_text(seen);
            }
        });
        if n != p {
            s.set_perms(n);
        }
        l.unread = 0;
        l.side(ui, &mut pick, true);
        if pick {
            self.pick();
        }
    }

    // ---------- técnico ----------

    fn viewing(&mut self, ctx: &Context) {
        let mut pick = false;
        let Some(l) = &mut self.live else { return };
        let s = l.s.clone();
        let p = s.perms();
        let bar = Frame::new().fill(PANEL).inner_margin(Margin::symmetric(12, 7));
        TopBottomPanel::top("bar").frame(bar).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (q, r) = ui.allocate_exact_size(vec2(16.0, 30.0), Sense::hover());
                icon(ui.painter(), q.center(), 15.0, Icon::Lock, GOOD);
                let t =
                    format!("Cifrada de ponta a ponta\nImpressão digital do outro computador\n{}", s.info.fingerprint);
                r.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, &t));
                r.on_hover_text(&t);
                ui.label(bold(&s.info.peer_name, 14.5)).on_hover_text(format!(
                    "ID {}\n{}\nCódigo {}",
                    format_id(s.info.peer_id),
                    s.info.os,
                    s.info.code
                ));
                let ms = s.rtt_ms.load(Ordering::Relaxed);
                let (c, t) = match ms {
                    0..=80 => (GOOD, "boa"),
                    81..=250 => (LIVE, "média"),
                    _ => (BAD, "fraca"),
                };
                ui.label(RichText::new(format!("{ms} ms")).size(13.0).color(c)).on_hover_text(format!("Ligação {t}"));
                ui.separator();

                let on = l.control && p.control;
                let t = if on { "A controlar" } else { "Só a ver" };
                let mut b = Button::new(RichText::new(t).color(if on { Color32::WHITE } else { INK }));
                if on {
                    b = b.fill(FILL);
                }
                let r = ui.add_enabled(p.control, b).on_hover_text("Ligar ou desligar o seu rato e teclado");
                if r.on_disabled_hover_text("O controlo não foi autorizado do outro lado.").clicked() {
                    l.control = !l.control;
                }
                ui.add_enabled_ui(on, |ui| {
                    ui.menu_button("Enviar teclas", |ui| {
                        // (tecla virtual, código físico, estendida)
                        const WIN: (u8, u8, bool) = (0x5B, 0x5B, true);
                        const ALT: (u8, u8, bool) = (0x12, 0x38, false);
                        for (t, combo) in [
                            ("Windows", &[WIN][..]),
                            ("Alt + Tab", &[ALT, (0x09, 0x0F, false)]),
                            ("Windows + D", &[WIN, (0x44, 0x20, false)]),
                            ("Gestor de Tarefas", &[(0x11, 0x1D, false), (0x10, 0x2A, false), (0x1B, 0x01, false)]),
                        ] {
                            if ui.button(t).clicked() {
                                let down = combo.iter().map(|k| (k, true));
                                for (&(vk, scan, ext), down) in down.chain(combo.iter().rev().map(|k| (k, false))) {
                                    s.send_input(Input::Key { vk, scan, ext, down });
                                }
                                ui.close();
                            }
                        }
                    });
                });
                if s.info.monitors.len() > 1 {
                    let old = l.monitor;
                    ComboBox::from_id_salt("mon").selected_text(&s.info.monitors[l.monitor]).show_ui(ui, |ui| {
                        for (i, m) in s.info.monitors.iter().enumerate() {
                            ui.selectable_value(&mut l.monitor, i, m);
                        }
                    });
                    if old != l.monitor {
                        s.set_monitor(l.monitor);
                    }
                }
                if quality_box(ui, "q", &mut l.quality) {
                    s.set_quality(l.quality);
                }
                ui.separator();
                let waiting = s.transfers().iter().filter(|t| !t.1.outgoing && t.1.state == FileState::Offered).count();
                let t = if waiting > 0 { format!("Ficheiros ({waiting})") } else { "Ficheiros".into() };
                let r = ui.add(Button::new(t).selected(l.explorer)).on_hover_text("Ver e trocar ficheiros com o outro computador");
                if r.clicked() {
                    l.explorer = !l.explorer;
                }
                ui.menu_button("Vista", |ui| {
                    ui.set_min_width(190.0);
                    if ui.button(if l.fit { "Tamanho real" } else { "Ajustar à janela" }).clicked() {
                        l.fit = !l.fit;
                        ui.close();
                    }
                    if ui.button(if l.full { "Sair de ecrã inteiro" } else { "Ecrã inteiro" }).clicked() {
                        l.full = !l.full;
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(l.full));
                        ui.close();
                    }
                    if ui.button(if l.paused { "Retomar imagem" } else { "Pausar imagem" }).clicked() {
                        l.paused = !l.paused;
                        s.set_paused(l.paused);
                        ui.close();
                    }
                });
                let t = match l.unread {
                    0 => "Mensagens".into(),
                    n => format!("Mensagens ({n})"),
                };
                // As ações da sessão ficam encostadas à direita.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(solid("Terminar", DANGER)).clicked() {
                        s.end("Terminou a sessão.");
                    }
                    if ui.add(Button::new(t).selected(l.panel)).clicked() {
                        l.panel = !l.panel;
                    }
                });
            });
        });
        if l.panel {
            l.unread = 0;
            let f = Frame::new().fill(BG).inner_margin(12);
            SidePanel::right("side").default_width(310.0).min_width(240.0).frame(f).show(ctx, |ui| l.side(ui, &mut pick, false));
        }
        if l.explorer {
            win::capture_keys(None);
            let f = Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12));
            CentralPanel::default().frame(f).show(ctx, |ui| l.explore(ui, &mut pick));
        } else {
            let back = Frame::new().fill(Color32::from_rgb(10, 11, 13));
            CentralPanel::default().frame(back).show(ctx, |ui| l.screen(ui, p));
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        if pick {
            self.pick();
        }
    }
}

impl Live {
    fn draw(&mut self, ctx: &Context, w: usize, h: usize, patches: Vec<Patch>) {
        if !self.s.perms().view {
            return;
        }
        let options = TextureOptions::LINEAR;
        if self.tex.is_none() || self.size != [w, h] {
            if w.max(h) > ctx.input(|i| i.max_texture_side) {
                return;
            }
            self.size = [w, h];
            self.tex = Some(ctx.load_texture("ecrã", ColorImage::filled([w, h], Color32::BLACK), options));
        }
        let tex = self.tex.as_mut().unwrap();
        for p in patches {
            let img = ColorImage::from_rgba_unmultiplied([p.w as usize, p.h as usize], &p.rgba);
            tex.set_partial([p.x as usize, p.y as usize], img, options);
        }
    }

    fn screen(&mut self, ui: &mut Ui, p: Perms) {
        let Some(tex) = &self.tex else {
            win::capture_keys(None);
            ui.centered_and_justified(|ui| {
                let t = if p.view { "A receber a imagem…" } else { "O utilizador remoto retirou a visualização." };
                ui.label(RichText::new(t).color(Color32::WHITE));
            });
            return;
        };
        let native = vec2(self.size[0] as f32, self.size[1] as f32) / ui.ctx().pixels_per_point();
        let (tid, fit) = (tex.id(), self.fit);
        let area = ui.available_size();
        let k = if fit { (area.x / native.x).min(area.y / native.y) } else { 1.0 };
        let size = native * k;
        let r = ScrollArea::both()
            .auto_shrink(false)
            .scroll_source(scroll_area::ScrollSource::SCROLL_BAR)
            .show(ui, |ui| {
                let pad = ((area - size) / 2.0).max(Vec2::ZERO);
                let (outer, _) = ui.allocate_exact_size(size.max(area - vec2(1.0, 1.0)), Sense::hover());
                let at = egui::Rect::from_min_size(outer.min + pad, size);
                let r = ui.interact(at, ui.id().with("remoto"), Sense::hover());
                let uv = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(tid, at, uv, Color32::WHITE);
                r
            })
            .inner;
        let on = self.control && p.control && p.view && !self.paused;
        let over = r.contains_pointer();
        // Sem controlo (ou fora da imagem) mostra onde está o cursor remoto.
        if !(on && over) {
            if let Some((x, y)) = self.cursor {
                let c = r.rect.min + vec2(x as f32, y as f32) / 65535.0 * r.rect.size();
                let pts = [(0.0, 0.0), (0.0, 16.0), (4.2, 12.4), (11.5, 11.5)].map(|(x, y)| c + vec2(x, y));
                let edge = Stroke::new(1.2_f32, Color32::BLACK);
                ui.painter_at(r.rect).add(Shape::convex_polygon(pts.to_vec(), Color32::WHITE, edge));
            }
        }
        self.input(ui, &r, on, over);
    }

    fn input(&mut self, ui: &mut Ui, r: &Response, on: bool, over: bool) {
        let focused = ui.input(|i| i.focused);
        let events = ui.input(|i| i.events.clone());
        if on {
            for e in events {
                match e {
                    egui::Event::PointerMoved(pos) if over || !self.held.is_empty() => {
                        let f = (pos - r.rect.min) / r.rect.size();
                        let n = |v: f32| (v.clamp(0.0, 1.0) * 65535.0) as u16;
                        let at = (n(f.x), n(f.y));
                        if self.at != Some(at) {
                            self.at = Some(at);
                            self.s.send_input(Input::Move { x: at.0, y: at.1 });
                        }
                    }
                    egui::Event::PointerButton { button, pressed, .. } => {
                        let b = match button {
                            PointerButton::Primary => proto::Button::Left,
                            PointerButton::Secondary => proto::Button::Right,
                            PointerButton::Middle => proto::Button::Middle,
                            PointerButton::Extra1 => proto::Button::X1,
                            PointerButton::Extra2 => proto::Button::X2,
                        };
                        if pressed && over {
                            self.keys = true;
                            ui.memory_mut(|m| {
                                if let Some(f) = m.focused() {
                                    m.surrender_focus(f)
                                }
                            });
                            self.held.push(b);
                            self.s.send_input(Input::Button { button: b, down: true });
                        } else if !pressed && self.held.contains(&b) {
                            self.held.retain(|h| *h != b);
                            self.s.send_input(Input::Button { button: b, down: false });
                        } else if pressed {
                            self.keys = false;
                        }
                    }
                    egui::Event::MouseWheel { unit, delta, .. } if over => {
                        self.wheel += delta * if unit == MouseWheelUnit::Point { 2.4 } else { 120.0 };
                        let (dx, dy) = (self.wheel.x as i16, self.wheel.y as i16);
                        if dx != 0 || dy != 0 {
                            self.wheel -= vec2(dx as f32, dy as f32);
                            // No Windows, horizontal positivo é para a direita.
                            self.s.send_input(Input::Wheel { dx: -dx, dy });
                        }
                    }
                    _ => {}
                }
            }
        } else {
            self.held.clear();
        }
        let typing = ui.memory(|m| m.focused().is_some());
        win::capture_keys((on && self.keys && focused && !typing).then_some(&self.s));
    }

    /// Mensagens e ficheiros, igual nos dois lados.
    fn side(&mut self, ui: &mut Ui, pick: &mut bool, with_files: bool) {
        let p = self.s.perms();
        ui.add_space(4.0);
        if with_files {
            ui.horizontal(|ui| {
                ui.label(bold("Ficheiros", 14.5));
                if ui.add_enabled(p.files, Button::new("Enviar ficheiros…")).clicked() {
                    *pick = true;
                }
                if !p.files {
                    ui.label(soft("Não autorizado"));
                }
            });
            let list = self.s.transfers();
            if !list.is_empty() {
                ScrollArea::vertical().id_salt("files").max_height(170.0).show(ui, |ui| {
                    for (id, t) in list.iter().rev() {
                        self.transfer(ui, *id, t);
                    }
                });
            }
            ui.separator();
        }
        ui.label(bold("Mensagens", 14.5));
        let room = (ui.available_height() - 48.0).max(40.0);
        ScrollArea::vertical().id_salt("chat").max_height(room).min_scrolled_height(room).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            for (mine, t) in &self.chat {
                let (fill, side) =
                    if *mine { (Color32::from_rgb(38, 79, 160), Align::Max) } else { (GREY, Align::Min) };
                ui.with_layout(Layout::top_down(side), |ui| {
                    Frame::new().fill(fill).corner_radius(6).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
                        ui.set_max_width(ui.available_width() * 0.85);
                        ui.label(t);
                    });
                });
            }
        });
        let hint = if p.chat { "Escrever mensagem" } else { "Mensagens não autorizadas" };
        let edit = TextEdit::singleline(&mut self.draft)
            .hint_text(hint)
            .margin(vec2(8.0, 7.0))
            .char_limit(MAX_CHAT)
            .desired_width(f32::INFINITY);
        let r = field(ui, p.chat, edit);
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.draft.trim().is_empty() {
            let t = std::mem::take(&mut self.draft);
            self.s.chat(&t);
            self.chat.push((true, t));
            r.request_focus();
        }
    }

    fn transfer(&mut self, ui: &mut Ui, id: u32, t: &Transfer) {
        ui.horizontal(|ui| {
            let (arrow, col, tip) = if t.outgoing { ("↑", ACCENT, "Enviado daqui") } else { ("↓", GOOD, "Recebido aqui") };
            ui.label(RichText::new(arrow).color(col).size(15.0)).on_hover_text(tip);
            ui.add(Label::new(&t.name).truncate()).on_hover_text(t.path.display().to_string());
        });
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            match t.state {
                FileState::Offered if t.outgoing => {
                    ui.label(soft(format!("À espera que aceitem · {}", bytes(t.size))));
                }
                FileState::Offered => {
                    if ui.add(solid("Aceitar", FILL)).clicked() {
                        if let Err(m) = self.s.accept_file(id) {
                            self.note = Some(m.clone());
                            self.chat.push((false, format!("[aviso] {m}")));
                        }
                    }
                    ui.label(soft(bytes(t.size)));
                }
                FileState::Active => {
                    let f = t.done as f32 / t.size.max(1) as f32;
                    ui.add(ProgressBar::new(f).desired_width(110.0).fill(FILL).show_percentage());
                    ui.label(soft(format!("{}/s", bytes(t.speed))));
                }
                FileState::Done if t.outgoing => {
                    ui.label(soft(format!("Enviado · {}", bytes(t.size))));
                }
                FileState::Done => {
                    ui.label(RichText::new(format!("Recebido · {}", bytes(t.size))).color(GOOD).size(13.5));
                    if ui.small_button("Mostrar").on_hover_text(t.path.display().to_string()).clicked() {
                        use std::os::windows::process::CommandExt;
                        let arg = format!("/select,\"{}\"", t.path.display());
                        let _ = std::process::Command::new("explorer.exe").raw_arg(arg).spawn();
                    }
                }
                FileState::Cancelled => {
                    ui.label(soft("Cancelado"));
                }
                FileState::Failed => {
                    ui.label(RichText::new("Falhou").color(BAD).size(13.5));
                }
            }
            if matches!(t.state, FileState::Offered | FileState::Active) {
                let label = if !t.outgoing && t.state == FileState::Offered { "Recusar" } else { "Cancelar" };
                if ui.small_button(label).clicked() {
                    self.s.cancel_file(id);
                }
            }
        });
        ui.add_space(4.0);
    }

    /// Envia um ficheiro: para a pasta remota aberta, se puder explorar;
    /// senão, o outro lado decide se aceita.
    fn send_file(&mut self, p: &std::path::Path) {
        let browse = self.s.perms().browse && !self.s.info.host;
        let r = if self.explorer && browse && !self.remote.path.is_empty() {
            self.s.upload(p, &self.remote.path)
        } else {
            if !self.explorer {
                self.panel = true;
            }
            self.s.offer_file(p)
        };
        match r {
            Ok(()) => self.note = None,
            Err(m) => {
                self.note = Some(m.clone());
                self.chat.push((false, format!("[aviso] {m}")));
            }
        }
    }

    // ---------- explorador (técnico) ----------

    fn explore(&mut self, ui: &mut Ui, pick: &mut bool) {
        let p = self.s.perms();
        let peer = if self.s.info.peer_name.is_empty() { "Computador remoto".to_string() } else { self.s.info.peer_name.clone() };
        if !self.local.loaded {
            self.local.open_local(String::new());
        }
        let browse = p.files && p.browse;
        if browse && !self.remote.loaded && !self.remote.loading {
            self.remote.loading = true;
            self.remote.req = self.s.list_dir("");
        }

        let list = self.s.transfers();
        let bottom = if list.is_empty() { 0.0 } else { 180.0 };
        let gap = 136.0;
        let full = ui.available_size();
        let w = ((full.x - gap) / 2.0 - 4.0).max(200.0);
        let h = (full.y - bottom - 34.0).max(180.0);

        // Linha de ajuda por cima.
        ui.horizontal(|ui| {
            let t = if !p.files {
                "A outra pessoa não autorizou ficheiros."
            } else if browse {
                "Escolha ficheiros de um lado e carregue em Enviar ou Receber. Também pode arrastá-los para esta janela."
            } else {
                "Pode enviar ficheiros: a outra pessoa aceita cada um. Para ver as pastas dela, peça autorização."
            };
            ui.label(soft(t));
            if let Some(n) = &self.note {
                ui.label(RichText::new(n).color(BAD).size(13.5));
            }
        });
        ui.add_space(6.0);

        let mut send_now: Vec<String> = Vec::new();
        let mut get_now: Vec<String> = Vec::new();
        ui.horizontal_top(|ui| {
            // Este computador.
            ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                pane_frame(ui, h, |ui| match pane(ui, &mut self.local, "Este computador", "local", p.files) {
                    Some(PaneAct::Open(path)) => self.local.open_local(path),
                    Some(PaneAct::Send(path)) => send_now.push(path),
                    None => {}
                });
            });

            // Ações ao meio.
            ui.allocate_ui_with_layout(vec2(gap, h), Layout::top_down(Align::Center), |ui| {
                ui.set_width(gap);
                ui.vertical_centered(|ui| {
                    ui.add_space((h / 2.0 - 70.0).max(0.0));
                    let out = self.local.chosen();
                    let can_send = p.files && !out.is_empty() && (!browse || !self.remote.path.is_empty());
                    let t = if out.len() > 1 { format!("Enviar {} →", out.len()) } else { "Enviar →".into() };
                    let r = ui.add_enabled(can_send, solid(&t, FILL).min_size(vec2(116.0, 36.0)));
                    let why = if !p.files {
                        "Ficheiros não autorizados."
                    } else if out.is_empty() && self.local.chosen_dirs() > 0 {
                        "Para já só ficheiros: abra a pasta e escolha-os."
                    } else if out.is_empty() {
                        "Escolha ficheiros à esquerda."
                    } else {
                        "Abra primeiro a pasta de destino à direita."
                    };
                    if r.on_disabled_hover_text(why).clicked() {
                        send_now.extend(out);
                    }
                    ui.add_space(10.0);
                    let back = self.remote.chosen();
                    let can_get = browse && !back.is_empty() && !self.local.path.is_empty();
                    let t = if back.len() > 1 { format!("← Receber {}", back.len()) } else { "← Receber".into() };
                    let r = ui.add_enabled(can_get, solid(&t, FILL).min_size(vec2(116.0, 36.0)));
                    let why = if !browse {
                        "Precisa de autorização para explorar."
                    } else if back.is_empty() && self.remote.chosen_dirs() > 0 {
                        "Para já só ficheiros: abra a pasta e escolha-os."
                    } else if back.is_empty() {
                        "Escolha ficheiros à direita."
                    } else {
                        "Abra primeiro a pasta de destino à esquerda."
                    };
                    if r.on_disabled_hover_text(why).clicked() {
                        get_now.extend(back);
                    }
                    if p.files && !browse {
                        ui.add_space(18.0);
                        let b = Button::new("Escolher…").min_size(vec2(116.0, 32.0));
                        let r = ui.add(b).on_hover_text("Escolher ficheiros a enviar; a outra pessoa aceita cada um");
                        if r.clicked() {
                            *pick = true;
                        }
                    }
                });
            });

            // Computador remoto.
            ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                pane_frame(ui, h, |ui| {
                    if browse {
                        match pane(ui, &mut self.remote, &peer, "remoto", true) {
                            Some(PaneAct::Open(path)) => {
                                self.remote.loading = true;
                                self.remote.req = self.s.list_dir(&path);
                            }
                            Some(PaneAct::Send(path)) if !self.local.path.is_empty() => get_now.push(path),
                            Some(PaneAct::Send(_)) => {
                                self.note = Some("Abra primeiro uma pasta neste computador, à esquerda.".into())
                            }
                            None => {}
                        }
                    } else {
                        ui.label(bold(&peer, 15.0));
                        ui.add_space((h / 2.0 - 100.0).max(0.0));
                        ui.vertical_centered(|ui| {
                            let (q, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                            icon(ui.painter(), q.center(), 30.0, Icon::Lock, SOFT);
                            ui.add_space(6.0);
                            ui.label("As pastas deste computador estão fechadas.");
                            ui.label(soft("Só a pessoa do outro lado as pode abrir."));
                            ui.add_space(10.0);
                            if self.asked {
                                ui.label(RichText::new("Pedido enviado. À espera de resposta…").color(LIVE));
                            } else if ui.add(solid("Pedir autorização", FILL).min_size(vec2(170.0, 34.0))).clicked() {
                                self.s.ask(Perms { files: true, browse: true, ..Perms::default() });
                                self.asked = true;
                            }
                        });
                    }
                });
            });
        });

        for path in send_now {
            self.send_file(std::path::Path::new(&path));
        }
        for path in get_now {
            let to = std::path::PathBuf::from(&self.local.path);
            match self.s.download(&path, &to) {
                Ok(()) => self.note = None,
                Err(m) => self.note = Some(m),
            }
        }
        // Atualiza a pasta local quando uma descarga acaba.
        let done = list.iter().filter(|t| !t.1.outgoing && t.1.state == FileState::Done).count();
        let key = Id::new("recebidos");
        if done != ui.data(|d| d.get_temp::<usize>(key).unwrap_or(0)) {
            ui.data_mut(|d| d.insert_temp(key, done));
            if !self.local.path.is_empty() {
                let (path, sel) = (self.local.path.clone(), std::mem::take(&mut self.local.sel));
                self.local.open_local(path);
                self.local.sel = sel;
            }
        }

        if !list.is_empty() {
            ui.add_space(10.0);
            ui.label(bold("Transferências", 14.5));
            ScrollArea::vertical().id_salt("trans").auto_shrink(false).show(ui, |ui| {
                for (id, t) in list.iter().rev() {
                    self.transfer(ui, *id, t);
                }
            });
        }
    }
}

fn pane_frame(ui: &mut Ui, h: f32, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(PANEL).corner_radius(6).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width() - 20.0);
        ui.set_height(h - 20.0);
        add(ui)
    });
}

/// Lista de uma pasta: clique escolhe (Ctrl para vários), duplo clique abre
/// a pasta ou envia o ficheiro para o outro lado.
fn pane(ui: &mut Ui, pn: &mut Pane, name: &str, id: &str, can_send: bool) -> Option<PaneAct> {
    let mut act = None;
    let home = !pn.path.is_empty();
    ui.horizontal(|ui| {
        ui.label(bold(name, 15.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, Icon::Refresh, "Atualizar", INK).clicked() {
                act = Some(PaneAct::Open(pn.path.clone()));
            }
            if icon_button(ui, Icon::Home, "Início", if home { INK } else { SOFT }).clicked() && home {
                act = Some(PaneAct::Open(String::new()));
            }
            if icon_button(ui, Icon::Up, "Pasta acima", if home { INK } else { SOFT }).clicked() && home {
                act = Some(PaneAct::Open(pn.parent()));
            }
        });
    });
    let t = pn.title();
    let r = Frame::new().fill(FIELD).corner_radius(4).inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(Label::new(RichText::new(&t).size(13.0)).truncate())
    });
    r.inner.on_hover_text(&t);
    ui.add_space(4.0);

    if pn.loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(soft("A abrir…"));
        });
        return act;
    }
    if let Some(e) = &pn.error {
        ui.label(RichText::new(e).color(BAD));
        return act;
    }
    if pn.entries.is_empty() {
        ui.label(soft("Pasta vazia."));
        return act;
    }
    let top = pn.path.is_empty();
    let rows = pn.entries.len();
    let ctrl = ui.input(|i| i.modifiers.command);
    let room = (ui.available_height() - 24.0).max(60.0);
    ScrollArea::vertical().id_salt(id).auto_shrink(false).max_height(room).show_rows(ui, 28.0, rows, |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for e in &pn.entries[range] {
            let (q, r) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
            let on = pn.sel.contains(&e.name);
            let p = ui.painter();
            if on {
                p.rect_filled(q, 4.0, Color32::from_rgb(38, 62, 110));
            } else if r.hovered() {
                p.rect_filled(q, 4.0, HOVER);
            }
            let y = q.center().y;
            let (i, c) = if e.dir { (Icon::Folder, LIVE) } else { (Icon::File, SOFT) };
            icon(p, pos2(q.left() + 14.0, y), 15.0, i, c);
            let shown = if e.label.is_empty() { &e.name } else { &e.label };
            let right = if top { 0.0 } else { 230.0 };
            let font = FontId::proportional(13.5);
            cell(p, pos2(q.left() + 30.0, y), Align2::LEFT_CENTER, shown, font, INK, q.width() - 36.0 - right);
            if !top {
                let small = FontId::proportional(12.5);
                if !e.dir {
                    cell(p, pos2(q.right() - 140.0, y), Align2::RIGHT_CENTER, &bytes(e.size), small.clone(), SOFT, 80.0);
                }
                let d = win::local_date(e.modified);
                cell(p, pos2(q.right() - 6.0, y), Align2::RIGHT_CENTER, &d, small, SOFT, 128.0);
            }
            let what = if e.dir { "Pasta" } else { "Ficheiro" };
            r.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, format!("{what} {shown}")));
            if r.double_clicked() {
                if e.dir {
                    act = Some(PaneAct::Open(pn.child(&e.name)));
                } else if can_send {
                    act = Some(PaneAct::Send(pn.child(&e.name)));
                }
            } else if r.clicked() {
                if !ctrl {
                    pn.sel.clear();
                }
                if on && ctrl {
                    pn.sel.remove(&e.name);
                } else {
                    pn.sel.insert(e.name.clone());
                }
            }
        }
    });
    let t = match pn.sel.len() {
        0 if top => String::new(),
        0 => format!("{rows} itens · Ctrl + clique escolhe vários"),
        1 => "1 escolhido · duplo clique abre ou envia".into(),
        n => format!("{n} escolhidos"),
    };
    ui.label(soft(t));
    act
}

/// Caixa de aviso que pede uma decisão.
fn alert(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(Color32::from_rgb(33, 45, 70))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(64, 98, 170)))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
}

fn asked_names(p: Perms) -> Vec<&'static str> {
    let mut v = Vec::new();
    if p.view {
        v.push("Ver o ecrã");
    }
    if p.control {
        v.push("Controlar rato e teclado");
    }
    if p.files && !p.browse {
        v.push("Enviar e receber ficheiros");
    }
    if p.browse {
        v.push("Explorar os seus ficheiros");
    }
    if p.chat {
        v.push("Trocar mensagens");
    }
    if p.clipboard {
        v.push("Copiar e colar texto");
    }
    v
}

/// Junta permissões; explorar implica ficheiros e controlo implica ver.
fn merge(a: Perms, b: Perms) -> Perms {
    let mut m = Perms {
        view: a.view || b.view,
        control: a.control || b.control,
        files: a.files || b.files || b.browse,
        chat: a.chat || b.chat,
        clipboard: a.clipboard || b.clipboard,
        browse: a.browse || b.browse,
    };
    m.view |= m.control;
    m
}

static CTX: std::sync::OnceLock<Context> = std::sync::OnceLock::new();

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        CTX.get_or_init(|| ctx.clone());
        self.events(ctx);
        // Arrastar um ficheiro para a janela durante a sessão.
        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            if let Some(p) = f.path {
                self.offer(&p);
            }
        }
        match self.live.as_ref().map(|l| l.s.info.host) {
            Some(false) => return self.viewing(ctx),
            Some(true) => {
                let f = Frame::new().fill(BG).inner_margin(12);
                CentralPanel::default().frame(f).show(ctx, |ui| self.hosting(ui));
                return;
            }
            None => {}
        }
        if self.incoming.is_none() {
            self.nav(ctx);
        }
        CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 20))).show(ctx, |ui| {
            // Textos longos não ocupam a janela toda, para se lerem bem.
            let mut area = ui.max_rect();
            let wide = matches!(self.page, Page::Home | Page::History);
            let max = if self.incoming.is_some() { 560.0 } else if wide { 1100.0 } else { 720.0 };
            if self.incoming.is_some() {
                area = area.shrink2(vec2(((area.width() - max) / 2.0).max(0.0), 0.0));
            } else {
                area.set_width(area.width().min(max));
            }
            ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
                if self.incoming.is_some() {
                    return self.consent(ui);
                }
                if let Some((m, bad)) = self.notice.clone().filter(|_| !matches!(self.page, Page::Home | Page::Settings)) {
                    card(ui, |ui| ui.label(RichText::new(m).color(if bad { BAD } else { INK })));
                }
                match self.page {
                    Page::Home => self.home(ui),
                    Page::Security => self.security(ui),
                    Page::Settings => self.settings(ui),
                    Page::History => self.history(ui),
                    Page::Help => self.help(ui),
                }
            });
        });
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        win::capture_keys(None);
        if let Some(l) = &self.live {
            l.s.end("A aplicação foi fechada.");
            // Dar tempo ao aviso de fim para sair.
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}
