# Servidor Remote Access numa imagem mínima, sem shell e sem root.
# Construir a partir da pasta do projeto:
#   docker build -f deploy/Dockerfile -t remote-access-server .

FROM rust:1-bookworm AS build
WORKDIR /src
# Sem o rust-toolchain.toml, que fixa a toolchain do Windows: aqui usa-se a da imagem.
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p remote-access-server && mkdir /data

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/remote-access-server /usr/local/bin/remote-access-server
# A chave do servidor fica aqui. Tem de sobreviver a atualizações: use um volume.
COPY --from=build --chown=65532:65532 /data /data
VOLUME /data
EXPOSE 47112/tcp
ENTRYPOINT ["/usr/local/bin/remote-access-server", "--key", "/data/remote-access-server.key"]
