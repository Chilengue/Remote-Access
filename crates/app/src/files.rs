//! Listagem de pastas, igual para este computador e para o remoto.
use crate::win;
use ra_core::proto::DirEntry;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, Prefix};
use std::time::UNIX_EPOCH;

/// Uma pasta enorme não pode encher a ligação nem a memória.
pub const MAX_ENTRIES: usize = 5000;

const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;

/// Pastas habituais e unidades: o ponto de partida do explorador.
pub fn start() -> Vec<DirEntry> {
    let mut v: Vec<DirEntry> = win::places()
        .into_iter()
        .map(|(p, l)| DirEntry { name: p.display().to_string(), label: l.into(), dir: true, size: 0, modified: 0 })
        .collect();
    v.extend(win::drives().into_iter().map(|(p, l)| DirEntry {
        name: p.display().to_string(),
        label: l,
        dir: true,
        size: 0,
        modified: 0,
    }));
    v
}

/// Caminho aceitável vindo do outro lado: absoluto, com letra de unidade ou
/// partilha de rede, sem `..` e sem os espaços de nomes `\\?\` e `\\.\`.
pub fn plain_path(s: &str) -> Option<&Path> {
    let p = Path::new(s);
    let mut parts = p.components();
    let ok_prefix = match parts.next() {
        Some(Component::Prefix(x)) => matches!(x.kind(), Prefix::Disk(_) | Prefix::UNC(..)),
        _ => false,
    };
    let ok = ok_prefix
        && p.is_absolute()
        && parts.all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && !s.contains(['*', '?', '"', '<', '>', '|']);
    ok.then_some(p)
}

/// Conteúdo de uma pasta: pastas primeiro, depois ficheiros, por nome.
/// Ficheiros ocultos ou de sistema ficam de fora, como no Explorador.
pub fn list(path: &str) -> Result<Vec<DirEntry>, String> {
    if path.is_empty() {
        return Ok(start());
    }
    let dir = plain_path(path).ok_or("Caminho inválido.")?;
    let rd = std::fs::read_dir(dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "Sem acesso a esta pasta.".to_string(),
        std::io::ErrorKind::NotFound => "A pasta já não existe.".to_string(),
        _ => "Não foi possível abrir a pasta.".to_string(),
    })?;
    let mut v = Vec::new();
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.file_attributes() & (HIDDEN | SYSTEM) != 0 {
            continue;
        }
        let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        v.push(DirEntry {
            name: e.file_name().to_string_lossy().into(),
            label: String::new(),
            dir: m.is_dir(),
            size: if m.is_dir() { 0 } else { m.len() },
            modified,
        });
        if v.len() >= MAX_ENTRIES {
            break;
        }
    }
    v.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_paths() {
        for ok in ["C:\\", "C:\\Users\\Ana\\Documents", "\\\\servidor\\partilha\\pasta"] {
            assert!(plain_path(ok).is_some(), "{ok}");
        }
        for bad in ["", "pasta", "C:pasta", "\\pasta", "C:\\a\\..\\b", "\\\\?\\C:\\", "\\\\.\\PhysicalDrive0", "C:\\*"] {
            assert!(plain_path(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn lists_folders_first() {
        let d = std::env::temp_dir().join(format!("ra-list-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Zeta")).unwrap();
        std::fs::write(d.join("alfa.txt"), "123").unwrap();
        let v = list(&d.display().to_string()).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(v.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect::<Vec<_>>(), [("Zeta", true, 0), ("alfa.txt", false, 3)]);
        assert!(start().iter().any(|e| e.name == "C:\\"));
    }
}
