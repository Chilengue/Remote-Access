#!/usr/bin/env bash
# Instala o servidor Remote Access num VPS Debian ou Ubuntu, como serviço do sistema.
# Copie a pasta do projeto para o VPS e, dentro dela:  sudo bash deploy/instalar.sh
# Correr outra vez atualiza o programa e mantém a chave.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ "$(id -u)" != 0 ]; then
    echo "Corra com sudo: sudo bash deploy/instalar.sh" >&2
    exit 1
fi

echo "== Ferramentas de compilação"
apt-get update -qq
apt-get install -y -qq build-essential curl ca-certificates >/dev/null

# Compila com o utilizador que chamou o sudo, não como root.
QUEM="${SUDO_USER:-root}"
como() { sudo -u "$QUEM" -H bash -c "$1"; }
como 'command -v cargo >/dev/null || [ -x "$HOME/.cargo/bin/cargo" ] ||
      curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable'

echo "== Compilar"
# O rust-toolchain.toml do projeto é para o Windows: aqui usa-se a toolchain do Linux.
como 'export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN=stable;
      cargo build --release --locked -p remote-access-server'

echo "== Instalar"
install -m 0755 target/release/remote-access-server /usr/local/bin/remote-access-server
install -m 0644 deploy/remote-access-server.service /etc/systemd/system/remote-access-server.service
systemctl daemon-reload
systemctl enable remote-access-server >/dev/null
systemctl restart remote-access-server

if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
    ufw allow 47112/tcp >/dev/null
    echo "Porta TCP 47112 aberta na firewall (ufw)."
fi

sleep 2
if ! systemctl is-active --quiet remote-access-server; then
    journalctl -u remote-access-server -n 20 --no-pager
    exit 1
fi
echo
journalctl -u remote-access-server -n 3 --no-pager -o cat
echo
echo "Pronto. Nos computadores, em Definições > Servidor de ligação, escreva:"
echo "  $(curl -4 -s --max-time 5 https://ifconfig.me || echo ENDERECO-DO-VPS):47112"
echo "Se o fornecedor do VPS tiver firewall própria, abra lá a porta TCP 47112."
echo "Guarde uma cópia de /var/lib/private/remote-access-server/remote-access-server.key"
