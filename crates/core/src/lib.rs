//! Protocolo e canal cifrado partilhados pela aplicação e pelo servidor.
pub mod proto;
pub mod secure;

/// Porta UDP usada para encontrar um ID na rede local.
pub const DISCOVERY_PORT: u16 = 47110;
/// Porta TCP onde a aplicação recebe pedidos diretos.
pub const PEER_PORT: u16 = 47111;
/// Porta TCP predefinida do servidor de ID/relay.
pub const SERVER_PORT: u16 = 47112;

/// `123456789` -> `123 456 789`
pub fn format_id(id: u32) -> String {
    let s = format!("{id:09}");
    format!("{} {} {}", &s[..3], &s[3..6], &s[6..])
}

/// Aceita o ID com ou sem espaços; devolve `None` se o formato for inválido.
pub fn parse_id(s: &str) -> Option<u32> {
    let d: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    if d.len() != 9 || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    d.parse().ok().filter(|n| *n >= 100_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn id_format() {
        assert_eq!(format_id(123456789), "123 456 789");
        assert_eq!(parse_id(" 123 456 789 "), Some(123456789));
        for bad in ["", "12345678", "1234567890", "023456789", "12345678a", "+12345678"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
    }
}
