# Remote Access

Assistência remota para Windows 10/11, leve e com autorização obrigatória.
Uma pessoa dá o seu ID, a outra pede acesso e nada começa sem a primeira aceitar.

## Rodar

Na pasta do projeto, em PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -File .\preparar.ps1   # só na primeira vez neste computador
cargo run --release -p remote-access
```

O programa fica em `target\release\remote-access.exe`. É um ficheiro único: pode copiá-lo
para outro computador e abri-lo, sem instalar nada.

## Usar

O mesmo programa serve para os dois lados: o seu ID está sempre à esquerda e o campo para
aceder a outro computador está sempre à direita.

1. Abra o programa nos dois computadores (os dois com esta versão).
2. Quem vai aceder escreve o ID do outro em **Aceder a outro computador** e carrega em **Ligar**.
3. No outro computador aparece o pedido. Confirmem por telefone que o código é igual,
   escolha o que autoriza e carregue em **Aceitar**.
4. Durante a sessão há um painel sempre visível para retirar permissões ou terminar.
   Quem acede tem uma barra com controlo, teclas especiais, ecrã, qualidade, vista,
   mensagens e ficheiros.

### Ficheiros

Na barra da sessão, **Ficheiros** abre um explorador com dois lados: **Este computador** à
esquerda e o outro computador à direita. Escolha ficheiros (Ctrl + clique para vários) e carregue
em **Enviar →** ou **← Receber**; um duplo clique abre uma pasta ou envia o ficheiro. Também pode
arrastar ficheiros do Explorador do Windows para a janela.

- Ver as pastas do outro computador exige a permissão **Explorar os meus ficheiros**, desligada por
  omissão. Quem ajuda pode carregar em **Pedir autorização**; a outra pessoa vê
  **Permitir / Recusar**.
- Sem essa permissão, cada ficheiro enviado aparece num aviso com **Aceitar / Recusar** e fica em
  `Transferências\Remote Access`.
- Nunca se substitui um ficheiro existente, e os ficheiros recebidos ficam marcados como vindos da
  Internet, para o Windows avisar antes de os abrir. Quem é ajudado vê no painel todas as
  transferências e a última pasta aberta.
- Para já transferem-se ficheiros, não pastas inteiras.

Com **Copiar e colar texto** autorizado, o texto copiado num computador pode ser colado no outro.
Conteúdo marcado como secreto por gestores de palavras-passe não é enviado.

Para não receber pedidos, desligue **Permitir que me acedam**: os pedidos são recusados sem
aparecer nada.

Se o Windows perguntar pela firewall, permita em redes privadas.

## Pela Internet

Na mesma rede não é preciso mais nada. Pela Internet é preciso um servidor com endereço
público, que encontra os IDs e encaminha os dados cifrados, sem os poder ler:

```powershell
cargo run --release -p remote-access-server -- --port 47112
```

Abra a porta TCP 47112 nesse servidor e escreva o endereço dele em **Definições**, nos dois
computadores.

### Hospedar num VPS Linux

Qualquer VPS pequeno serve (1 vCPU, 512 MB). Há duas formas, ambas na pasta `deploy`:

- **Serviço do sistema** (Debian ou Ubuntu). Copie a pasta do projeto para o VPS e, dentro dela:

  ```bash
  sudo bash deploy/instalar.sh
  ```

  Compila, instala como serviço sem privilégios, abre a porta no `ufw` e mostra a impressão
  digital e o endereço a pôr nas Definições. Correr outra vez atualiza e mantém a chave.
  Registo: `journalctl -u remote-access-server`.

- **Docker**:

  ```bash
  cd deploy && docker compose up -d --build
  docker compose logs servidor     # impressão digital
  ```

  A chave fica no volume `chave`.

Se o fornecedor do VPS tiver uma firewall própria, abra lá também a porta TCP 47112. Para que o programa já venha com o servidor indicado, compile-o assim:

```powershell
$env:REMOTE_ACCESS_SERVER = "servidor.exemplo.pt:47112"
cargo build --release -p remote-access
```

No primeiro arranque o servidor cria `remote-access-server.key` na pasta atual (ou no caminho
dado com `--key`) e mostra a sua impressão digital. Guarde uma cópia do ficheiro: sem ele, os
clientes avisam que a identidade do servidor mudou e recusam ligar.

| Porta | Uso |
| --- | --- |
| UDP 47110 | encontrar o ID na rede local |
| TCP 47111 | ligação direta entre computadores |
| TCP 47112 | servidor |

## Dados guardados

Em `%LOCALAPPDATA%\RemoteAccess`: definições, identidade (cifrada pelo Windows), histórico,
chaves conhecidas e registo de segurança. As mensagens e o conteúdo do ecrã não são guardados.

## Limites atuais

- Não há instalador, atualização automática nem acesso sem ninguém presente.
- Não controla janelas de administrador nem o ecrã de segurança do Windows.
- Pela Internet os dados passam sempre pelo servidor, salvo se indicar um endereço acessível.
- A chave do servidor é memorizada na primeira ligação. Nessa primeira vez, compare a impressão
  digital em **Segurança** com a que o servidor mostra.
- O executável não está assinado, por isso o Windows pode avisar que o editor é desconhecido.

## Segurança

- Cifra de ponta a ponta: Noise XX com X25519, ChaCha20-Poly1305 e BLAKE2s, com chaves novas em
  cada sessão. O servidor só vê dados cifrados.
- O código de seis algarismos, igual nos dois ecrãs, revela um intermediário.
- Se a chave de um computador ou servidor conhecido mudar, a ligação é recusada.
- A chave privada é cifrada pelo Windows (DPAPI). Na máquina do servidor, proteja o ficheiro
  `.key` com permissões de acesso.

Para o Windows mostrar o nome do editor é preciso um certificado de assinatura de código emitido
por uma entidade reconhecida, em seu nome ou da sua empresa. Depois de o ter:

```powershell
signtool sign /a /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 target\release\remote-access.exe
```

## Testes

```powershell
cargo test --workspace
```

Feche o programa antes: o teste da rede local precisa da porta UDP 47110.

Há dois testes que mexem a sério neste computador e por isso só correm quando pedidos: um move
o rato e carrega numa tecla sem efeito (F24), o outro usa a área de transferência e só corre se ela estiver vazia.

```powershell
cargo test -p remote-access --lib -- --ignored real_mouse_and_keyboard
```
