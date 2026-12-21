use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 3;

/// Permissões separadas (SEG-03). Quem decide é sempre o computador remoto.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Perms {
    pub view: bool,
    pub control: bool,
    pub files: bool,
    pub chat: bool,
    /// Texto copiado num lado pode ser colado no outro.
    pub clipboard: bool,
    /// Ver as pastas do computador remoto, descarregar ficheiros e pôr lá ficheiros.
    /// Só tem efeito com `files`.
    pub browse: bool,
}

impl Perms {
    pub const ALL: Perms = Perms { view: true, control: true, files: true, chat: true, clipboard: true, browse: true };
    pub fn and(self, o: Perms) -> Perms {
        Perms {
            view: self.view && o.view,
            control: self.control && o.control,
            files: self.files && o.files,
            chat: self.chat && o.chat,
            clipboard: self.clipboard && o.clipboard,
            browse: self.browse && o.browse,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Best,
    Balanced,
    Fast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    Declined,
    Busy,
    Timeout,
    TooMany,
    Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    /// Posição no monitor partilhado, normalizada para 0..=65535.
    Move { x: u16, y: u16 },
    Button { button: Button, down: bool },
    Wheel { dx: i16, dy: i16 },
    Key { vk: u8, scan: u8, ext: bool, down: bool },
    ReleaseAll,
}

/// Região do ecrã alterada, codificada em JPEG.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    #[serde(with = "serde_bytes")]
    pub jpeg: Vec<u8>,
}

/// Mensagens entre os dois computadores, sempre dentro do canal cifrado.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    Hello { version: u16, name: String, want: Perms },
    Accept { perms: Perms, name: String, os: String, monitors: Vec<String> },
    Refuse(Refusal),
    Perms(Perms),
    Monitor(u8),
    Quality(Quality),
    Pause(bool),
    Frame { seq: u32, w: u16, h: u16, rects: Vec<Rect> },
    FrameAck(u32),
    /// Posição do cursor remoto em 0..=65535; `None` se estiver noutro monitor.
    Cursor(Option<(u16, u16)>),
    Input(Input),
    Chat(String),
    Clipboard(String),
    FileOffer { id: u32, name: String, size: u64 },
    FileAccept(u32),
    FileCancel(u32),
    FileChunk {
        id: u32,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    FileAck { id: u32, received: u64 },
    /// Técnico: pôr um ficheiro nesta pasta do computador remoto (precisa de `browse`).
    FilePut { id: u32, name: String, size: u64, dir: String },
    /// Técnico: pedir este ficheiro do computador remoto (precisa de `browse`).
    FileGet { id: u32, path: String },
    /// Técnico: conteúdo de uma pasta; vazio = unidades e pastas habituais.
    ListDir { req: u32, path: String },
    Dir { req: u32, path: String, entries: Vec<DirEntry>, error: Option<String> },
    /// Técnico: pedir mais permissões. Quem decide é sempre o computador remoto.
    Ask(Perms),
    Ping(u64),
    Pong(u64),
    Bye,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    /// Nome dentro da pasta; na lista inicial, o caminho completo.
    pub name: String,
    /// Nome a mostrar, se for diferente (ex.: «Documentos»).
    pub label: String,
    pub dir: bool,
    pub size: u64,
    /// Segundos desde 1970.
    pub modified: u64,
}

/// Mensagens com o servidor de ID/relay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Srv {
    // cliente -> servidor
    Register,
    Connect { id: u32 },
    Attach { token: [u8; 16] },
    Ping,
    // servidor -> cliente
    Registered,
    Denied,
    Incoming { token: [u8; 16] },
    /// A partir daqui o TCP é um túnel cego entre os dois computadores.
    Ready,
    Unavailable,
    Pong,
}

/// Limpa texto recebido antes de o mostrar (sem controlos nem marcas bidi).
pub fn clean_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF)
        })
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Reduz um nome recebido a um nome de ficheiro simples e válido no Windows.
pub fn safe_file_name(s: &str) -> String {
    let base = s.rsplit(['/', '\\']).next().unwrap_or("");
    let mut n: String = clean_text(base, 150)
        .chars()
        .map(|c| if "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    n = n.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    let stem = n.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let dev = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4);
    if n.is_empty() {
        "ficheiro".into()
    } else if dev {
        format!("_{n}")
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_names_cannot_escape() {
        assert_eq!(safe_file_name("..\\..\\Startup\\a.bat"), "a.bat");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("a.txt:evil"), "a.txt_evil");
        assert_eq!(safe_file_name("C:"), "C_");
        assert_eq!(safe_file_name(".."), "ficheiro");
        assert_eq!(safe_file_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_file_name("COM1"), "_COM1");
        assert_eq!(safe_file_name("foto\u{202e}gpj.exe"), "fotogpj.exe");
        assert_eq!(safe_file_name("relatório final.pdf"), "relatório final.pdf");
    }
}
