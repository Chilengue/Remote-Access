//! Interface. Uma só janela: início, pedido, sessão do técnico ou, no
//! computador remoto, um painel pequeno sempre visível.
use eframe::egui::{self, *};
use ra_core::format_id;
use ra_core::proto::{self, Input, Perms, Quality};
use remote_access::config::{Config, Entry};
use remote_access::net::{Engine, Event, Online, Phase, Request};
use remote_access::session::{FileState, Patch, Session, SessionEvent, Transfer, MAX_CHAT};
use remote_access::win;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

pub const HOME_SIZE: [f32; 2] = [420.0, 520.0];
const HOST_SIZE: [f32; 2] = [340.0, 470.0];
const HOST_SMALL: [f32; 2] = [340.0, 92.0];

const INK: Color32 = Color32::from_rgb(27, 38, 49);
const SOFT: Color32 = Color32::from_rgb(95, 108, 120);
const BG: Color32 = Color32::from_rgb(243, 246, 247);
const LINE: Color32 = Color32::from_rgb(215, 222, 226);
const ACCENT: Color32 = Color32::from_rgb(13, 92, 99);
const DANGER: Color32 = Color32::from_rgb(179, 38, 30);
const LIVE: Color32 = Color32::from_rgb(196, 84, 12);
const GOOD: Color32 = Color32::from_rgb(34, 122, 74);

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Home,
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
}

pub fn style(ctx: &Context) {
    ctx.set_theme(Theme::Light);
    // Letra do próprio Windows: integra-se melhor e não pesa no executável.
    let mut f = FontDefinitions::default();
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
    for (name, file) in [("ui", "segoeui.ttf"), ("bold", "seguisb.ttf")] {
        let family = if name == "ui" { FontFamily::Proportional } else { FontFamily::Name("bold".into()) };
        let fallback = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let list = f.families.entry(family).or_insert(fallback);
        if let Ok(b) = std::fs::read(dir.join(file)) {
            list.insert(0, name.into());
            f.font_data.insert(name.into(), Arc::new(FontData::from_owned(b)));
        }
    }
    ctx.set_fonts(f);
    ctx.style_mut_of(Theme::Light, |s| {
        use TextStyle::*;
        for (t, size) in [(Small, 12.0), (Body, 14.5), (Button, 14.5), (Heading, 20.0)] {
            s.text_styles.insert(t, FontId::proportional(size));
        }
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = Color32::WHITE;
        v.override_text_color = None;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        v.widgets.noninteractive.fg_stroke.color = INK;
        v.widgets.noninteractive.bg_stroke.color = LINE;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(5);
            w.fg_stroke.color = INK;
        }
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(228, 234, 236);
        v.widgets.inactive.bg_fill = Color32::from_rgb(228, 234, 236);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(214, 224, 227);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    });
}

fn bold(t: impl Into<String>, size: f32) -> RichText {
    RichText::new(t).font(FontId::new(size, FontFamily::Name("bold".into()))).color(INK)
}

fn soft(t: impl Into<String>) -> RichText {
    RichText::new(t).color(SOFT).size(13.0)
}

fn solid(t: &str, fill: Color32) -> Button<'static> {
    Button::new(RichText::new(t).color(Color32::WHITE)).fill(fill)
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(8)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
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
            history: Vec::new(),
            e,
        }
    }

    fn events(&mut self, ctx: &Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Online(o) => self.online = o,
                Event::Incoming(r) => {
                    self.notice = None;
                    self.incoming = Some((r.clone(), r.want));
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
        });
        if host {
            // Aviso permanente: por cima de tudo e sem botão de minimizar.
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
            ctx.send_viewport_cmd(ViewportCommand::EnableButtons { close: true, minimized: false, maximize: false });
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
                if !l.s.info.host && !l.s.perms().view {
                    l.tex = None;
                }
            }
            SessionEvent::Ended(m) => {
                win::capture_keys(None);
                self.live = None;
                self.notice = Some((m, false));
                for c in [
                    ViewportCommand::Fullscreen(false),
                    ViewportCommand::Maximized(false),
                    ViewportCommand::WindowLevel(WindowLevel::Normal),
                    ViewportCommand::EnableButtons { close: true, minimized: true, maximize: true },
                    ViewportCommand::InnerSize(HOME_SIZE.into()),
                ] {
                    ctx.send_viewport_cmd(c);
                }
            }
        }
    }

    fn offer(&mut self, p: &std::path::Path) {
        if let Some(l) = &mut self.live {
            l.panel = true;
            if let Err(m) = l.s.offer_file(p) {
                l.chat.push((false, format!("[aviso] {m}")));
            }
        }
    }

    // ---------- ecrã inicial ----------

    fn home(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(bold("Este computador", 15.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (c, t) = match self.online {
                        Online::LanOnly => (GOOD, "Rede local"),
                        Online::Connecting => (LIVE, "A ligar ao servidor…"),
                        Online::Yes => (GOOD, "Online"),
                        Online::Denied => (DANGER, "ID recusado pelo servidor"),
                    };
                    ui.label(soft(t));
                    dot(ui, c);
                });
            });
            let id = format_id(self.e.id());
            ui.horizontal(|ui| {
                ui.add(Label::new(bold(&id, 36.0).color(ACCENT)).selectable(true));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let now = ui.input(|i| i.time);
                    let recent = now - self.copied < 1.5;
                    if ui.button(if recent { "Copiado" } else { "Copiar" }).clicked() {
                        ui.ctx().copy_text(id.clone());
                        self.copied = now;
                        ui.ctx().request_repaint_after(Duration::from_millis(1600));
                    }
                });
            });
            ui.label(soft(format!("{}. Partilhe este ID com quem o vai ajudar.", self.e.config().name)));
        });
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.label(bold("Ligar a outro computador", 15.0));
            let waiting = self.phase.is_some();
            ui.horizontal(|ui| {
                let w = ui.available_width() - 108.0;
                let r = ui.add_enabled(
                    !waiting,
                    TextEdit::singleline(&mut self.target)
                        .hint_text("ID do computador remoto")
                        .font(FontId::proportional(18.0))
                        .margin(vec2(10.0, 8.0))
                        .char_limit(120)
                        .desired_width(w - 20.0),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let b = solid(if waiting { "Cancelar" } else { "Conectar" }, if waiting { SOFT } else { ACCENT });
                let go = ui.add_sized([100.0, 38.0], b).clicked();
                if waiting && go {
                    self.e.cancel();
                    self.phase = None;
                } else if !waiting && (go || enter) {
                    self.request();
                }
            });
            match &self.phase {
                Some(Phase::Waiting { code }) => {
                    ui.label("À espera de autorização no computador remoto.");
                    ui.horizontal(|ui| {
                        ui.label(soft("Código de verificação"));
                        ui.label(bold(code, 18.0));
                    });
                    ui.label(soft("Confirme por telefone que a outra pessoa vê o mesmo código."));
                }
                Some(p) => {
                    ui.horizontal(|ui| {
                        ui.add(Spinner::new().size(14.0).color(ACCENT));
                        ui.label(if *p == Phase::Searching { "A procurar…" } else { "A negociar ligação…" });
                    });
                }
                None => {
                    if let Some((m, bad)) = &self.notice {
                        ui.label(RichText::new(m).color(if *bad { DANGER } else { INK }));
                    }
                }
            }
        });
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
        let Some((r, p)) = &mut self.incoming else { return };
        let mut answer = None;
        card(ui, |ui| {
            ui.label(bold("Pedido de acesso a este computador", 17.0));
            let who = if r.name.is_empty() { "Sem nome" } else { &r.name };
            ui.label(format!("{who}, ID {}", format_id(r.id)));
            ui.label(soft("O nome é escolhido por quem pede. Aceite apenas se estava à espera deste contacto."));
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Código de verificação");
                ui.label(bold(&r.code, 22.0).color(ACCENT));
            });
            ui.label(soft("Tem de ser igual ao código que a outra pessoa vê."));
            ui.separator();
            ui.label(bold("O que autoriza", 14.5));
            ui.add_enabled(false, Checkbox::new(&mut true, "Ver o seu ecrã"));
            for (on, want, t) in [
                (&mut p.control, r.want.control, "Controlar o rato e o teclado"),
                (&mut p.files, r.want.files, "Enviar e receber ficheiros"),
                (&mut p.chat, r.want.chat, "Trocar mensagens"),
            ] {
                if want {
                    ui.checkbox(on, t);
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(solid("Aceitar", ACCENT)).clicked() {
                    answer = Some(Some(Perms { view: true, ..*p }));
                }
                if ui.button("Aceitar só para ver").clicked() {
                    answer = Some(Some(Perms { view: true, control: false, files: false, chat: r.want.chat }));
                }
                if ui.add(solid("Recusar", DANGER)).clicked() {
                    answer = Some(None);
                }
            });
            ui.label(soft(format!("Pode terminar a qualquer momento. O pedido expira em {} s.", r.seconds_left())));
        });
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
        card(ui, |ui| {
            ui.label(bold("Definições", 17.0));
            ui.label("Nome deste computador");
            ui.add(TextEdit::singleline(&mut self.draft.name).char_limit(40).desired_width(f32::INFINITY));
            ui.label("Servidor de ligação (para usar pela Internet)");
            ui.add(
                TextEdit::singleline(&mut self.draft.server)
                    .hint_text("exemplo.com ou 203.0.113.5:47112")
                    .char_limit(200)
                    .desired_width(f32::INFINITY),
            );
            ui.label(soft("Vazio: só funciona na rede local ou por endereço IP."));
            ui.horizontal(|ui| {
                ui.label("Qualidade de imagem");
                quality_box(ui, "q-cfg", &mut self.draft.quality);
            });
            ui.horizontal(|ui| {
                ui.label("Tamanho máximo por ficheiro (MB)");
                ui.add(TextEdit::singleline(&mut self.max_mb).char_limit(7).desired_width(80.0));
            });
            ui.horizontal(|ui| {
                if ui.add(solid("Guardar", ACCENT)).clicked() {
                    self.draft.name = proto::clean_text(&self.draft.name, 40);
                    self.draft.server = self.draft.server.trim().to_string();
                    self.notice = Some(match self.max_mb.trim().parse::<u64>() {
                        Ok(n) if n > 0 => {
                            self.draft.max_file_mb = n;
                            match self.e.set_config(self.draft.clone()) {
                                Ok(()) => ("Definições guardadas.".into(), false),
                                Err(_) => ("Não foi possível guardar as definições.".into(), true),
                            }
                        }
                        _ => ("Indique o tamanho máximo em MB, por exemplo 2048.".into(), true),
                    });
                }
                if let Some((m, bad)) = &self.notice {
                    ui.label(RichText::new(m).color(if *bad { DANGER } else { GOOD }));
                }
            });
        });
    }

    fn history(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(bold("Histórico", 17.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.history.is_empty() && ui.button("Apagar histórico").clicked() {
                    self.e.store.clear_history();
                    self.history.clear();
                }
            });
        });
        if self.history.is_empty() {
            ui.label(soft("Ainda não há sessões neste computador."));
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for h in &self.history {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(bold(format_id(h.peer), 15.0));
                        ui.label(&h.name);
                    });
                    let way = if h.hosted { "Recebeu assistência" } else { "Deu assistência" };
                    ui.label(soft(format!("{}, {}. {way}.", h.when, duration(h.seconds))));
                    ui.label(soft(&h.result));
                });
            }
        });
    }

    fn help(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            card(ui, |ui| {
                ui.label(bold("Ajuda", 17.0));
                for (t, b) in [
                    ("Receber ajuda", "Diga o seu ID a quem o vai ajudar. Quando o pedido aparecer, confirme o código por telefone e escolha o que autoriza."),
                    ("Ajudar alguém", "Escreva o ID da outra pessoa e carregue em Conectar. Espere que ela aceite."),
                    ("Pela Internet", "Os dois computadores têm de usar o mesmo servidor de ligação, indicado nas Definições. Na mesma rede não é preciso servidor."),
                    ("Se não ligar", "Permita o Remote Access na firewall do Windows em redes privadas. O Windows não deixa controlar janelas de administrador."),
                    ("Privacidade", "A sessão é cifrada entre os dois computadores. Só ficam guardados, neste computador, a data, a duração, o ID e o resultado. Pode apagá-los no Histórico."),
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
            if let Some(p) = rfd::FileDialog::new().set_title("Escolher ficheiro a enviar").pick_file() {
                let _ = tx.send(p);
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
        });
    }

    // ---------- computador remoto ----------

    fn hosting(&mut self, ui: &mut Ui) {
        let mut pick = false;
        let Some(l) = &mut self.live else { return };
        let s = l.s.clone();
        let p = s.perms();
        Frame::new().fill(LIVE).inner_margin(12).corner_radius(8).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let white = |t: String| RichText::new(t).color(Color32::WHITE);
            ui.horizontal(|ui| {
                let state = match (p.view, p.control) {
                    (true, true) => "A ver e a controlar",
                    (true, false) => "A ver o seu ecrã",
                    _ => "Ligado, sem ver o ecrã",
                };
                ui.vertical(|ui| {
                    ui.label(bold(state, 15.0).color(Color32::WHITE));
                    let name = if s.info.peer_name.is_empty() { "Sem nome" } else { &s.info.peer_name };
                    ui.add(Label::new(white(format!("{name}, {}", format_id(s.info.peer_id))).size(13.0)).truncate());
                });
            });
            ui.horizontal(|ui| {
                if ui.add(solid("Terminar", DANGER)).clicked() {
                    s.end("Terminou a sessão.");
                }
                if ui.button(if l.small { "Mais" } else { "Menos" }).clicked() {
                    l.small = !l.small;
                    let size = if l.small { HOST_SMALL } else { HOST_SIZE };
                    ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(size.into()));
                }
                ui.label(white(duration(s.started.elapsed().as_secs())));
            });
        });
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        if l.small {
            return;
        }
        let mut n = p;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut n.view, "Ver ecrã");
            ui.add_enabled(n.view, Checkbox::new(&mut n.control, "Controlar"));
            ui.checkbox(&mut n.files, "Ficheiros");
            ui.checkbox(&mut n.chat, "Mensagens");
        });
        if !n.view {
            n.control = false;
        }
        if n != p {
            s.set_perms(n);
        }
        ui.separator();
        l.unread = 0;
        l.side(ui, &mut pick);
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
        TopBottomPanel::top("bar").frame(Frame::new().fill(Color32::WHITE).inner_margin(8)).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(bold(&s.info.peer_name, 15.0)).on_hover_text(format!(
                    "{}\n{}\nCódigo {}",
                    format_id(s.info.peer_id),
                    s.info.os,
                    s.info.code
                ));
                let ms = s.rtt_ms.load(Ordering::Relaxed);
                let (c, t) = match ms {
                    0..=80 => (GOOD, "boa"),
                    81..=250 => (LIVE, "média"),
                    _ => (DANGER, "fraca"),
                };
                dot(ui, c);
                ui.label(soft(format!("{ms} ms"))).on_hover_text(format!("Ligação {t}"));
                ui.separator();
                let mut on = l.control && p.control;
                let r = ui.add_enabled(p.control, Checkbox::new(&mut on, "Controlar"));
                if r.changed() {
                    l.control = on;
                }
                r.on_disabled_hover_text("O utilizador remoto não autorizou o controlo.");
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
                ui.add_enabled_ui(on, |ui| {
                    ui.menu_button("Teclas", |ui| {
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
                if ui.button(if l.fit { "Tamanho real" } else { "Ajustar" }).clicked() {
                    l.fit = !l.fit;
                }
                if ui.button(if l.full { "Sair de ecrã inteiro" } else { "Ecrã inteiro" }).clicked() {
                    l.full = !l.full;
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(l.full));
                }
                if ui.button(if l.paused { "Retomar" } else { "Pausar" }).clicked() {
                    l.paused = !l.paused;
                    s.set_paused(l.paused);
                }
                let open = s.transfers().iter().filter(|t| !t.1.outgoing && t.1.state == FileState::Offered).count();
                let t = match l.unread + open {
                    0 => "Mensagens e ficheiros".into(),
                    n => format!("Mensagens e ficheiros ({n})"),
                };
                if ui.selectable_label(l.panel, t).clicked() {
                    l.panel = !l.panel;
                }
                if ui.add(solid("Terminar", DANGER)).clicked() {
                    s.end("Terminou a sessão.");
                }
            });
        });
        if l.panel {
            l.unread = 0;
            SidePanel::right("side").default_width(300.0).min_width(240.0).show(ctx, |ui| l.side(ui, &mut pick));
        }
        let back = Frame::new().fill(Color32::from_rgb(32, 38, 43));
        CentralPanel::default().frame(back).show(ctx, |ui| l.screen(ui, p));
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
    fn side(&mut self, ui: &mut Ui, pick: &mut bool) {
        let p = self.s.perms();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(bold("Ficheiros", 14.5));
            if ui.add_enabled(p.files, Button::new("Enviar…")).clicked() {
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
        ui.label(bold("Mensagens", 14.5));
        let room = (ui.available_height() - 48.0).max(40.0);
        ScrollArea::vertical().id_salt("chat").max_height(room).min_scrolled_height(room).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            for (mine, t) in &self.chat {
                let (fill, side) =
                    if *mine { (Color32::from_rgb(214, 232, 233), Align::Max) } else { (Color32::WHITE, Align::Min) };
                ui.with_layout(Layout::top_down(side), |ui| {
                    Frame::new().fill(fill).corner_radius(6).inner_margin(8).show(ui, |ui| {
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
        let r = ui.add_enabled(p.chat, edit);
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.draft.trim().is_empty() {
            let t = std::mem::take(&mut self.draft);
            self.s.chat(&t);
            self.chat.push((true, t));
            r.request_focus();
        }
    }

    fn transfer(&mut self, ui: &mut Ui, id: u32, t: &Transfer) {
        ui.add(Label::new(format!("{} {}", if t.outgoing { "Enviar:" } else { "Receber:" }, t.name)).truncate())
            .on_hover_text(&t.name);
        ui.horizontal(|ui| {
            match t.state {
                FileState::Offered if t.outgoing => {
                    ui.label(soft(format!("{}, à espera que aceitem", bytes(t.size))));
                }
                FileState::Offered => {
                    ui.label(soft(bytes(t.size)));
                    if ui.add(solid("Aceitar", ACCENT)).clicked() {
                        if let Err(m) = self.s.accept_file(id) {
                            self.chat.push((false, format!("[aviso] {m}")));
                        }
                    }
                }
                FileState::Active => {
                    let f = t.done as f32 / t.size.max(1) as f32;
                    ui.add(ProgressBar::new(f).desired_width(100.0).fill(ACCENT).show_percentage());
                    ui.label(soft(format!("{}/s", bytes(t.speed))));
                }
                FileState::Done if t.outgoing => {
                    ui.label(soft(format!("{}, enviado", bytes(t.size))));
                }
                FileState::Done => {
                    ui.label(soft(format!("{}, guardado", bytes(t.size))));
                    if ui.button("Abrir pasta").clicked() {
                        if let Some(d) = t.path.parent() {
                            let _ = std::process::Command::new("explorer.exe").arg(d).spawn();
                        }
                    }
                }
                FileState::Cancelled => {
                    ui.label(soft("Cancelado"));
                }
                FileState::Failed => {
                    ui.label(RichText::new("Falhou").color(DANGER));
                }
            }
            if matches!(t.state, FileState::Offered | FileState::Active) {
                let label = if !t.outgoing && t.state == FileState::Offered { "Recusar" } else { "Cancelar" };
                if ui.button(label).clicked() {
                    self.s.cancel_file(id);
                }
            }
        });
    }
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
                let f = Frame::new().fill(BG).inner_margin(8);
                CentralPanel::default().frame(f).show(ctx, |ui| self.hosting(ui));
                return;
            }
            None => {}
        }
        TopBottomPanel::top("nav").frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 10))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let old = self.page;
                for (p, t) in [
                    (Page::Home, "Ligação"),
                    (Page::History, "Histórico"),
                    (Page::Settings, "Definições"),
                    (Page::Help, "Ajuda"),
                ] {
                    ui.selectable_value(&mut self.page, p, t);
                }
                if old != self.page {
                    self.notice = None;
                    if self.page == Page::History {
                        self.history = self.e.store.history();
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(soft(concat!("v", env!("CARGO_PKG_VERSION"))));
                });
            });
        });
        let f = Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 4));
        CentralPanel::default().frame(f).show(ctx, |ui| {
            if self.incoming.is_some() {
                return self.consent(ui);
            }
            match self.page {
                Page::Home => self.home(ui),
                Page::Settings => self.settings(ui),
                Page::History => self.history(ui),
                Page::Help => self.help(ui),
            }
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
