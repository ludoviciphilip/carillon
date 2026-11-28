# Carillon

App de comunicação P2P no estilo Discord (amigos, servidores, chat, voz, vídeo,
tela e arquivos), 100% Rust, sem servidor central. Irmão do
[Belfry](https://github.com/ludoviciphilip/belfry).

```
crates/
  carillon/         app (interface Iced)
  carillon-core/    rede P2P (iroh), protocolo, SQLite, arquivos
  carillon-probe/   fase 0: teste de conexão em linha de comando
scripts/
  seed-demo.sh      cria amigos-robô e dados de exemplo
  shots.sh          capturas automáticas da interface
```

## Fase 1 (atual): amigos, mensagens e arquivos

- Identidade = chave ed25519 gerada no primeiro uso (`identity.key`); o ID nunca muda.
- Amizade por código `CAR…` (ID + endereços + apelido). Pedido → aceitar/recusar.
  Se os dois se adicionam, vira amizade direto.
- Uma conexão QUIC por amigo; presença online/offline, "digitando…", caminho
  (P2P direto ou relay) e latência no topo da conversa.
- Mensagens guardadas só nos dois PCs (SQLite). Quem está offline recebe quando
  voltar (fila com confirmação de entrega ✓✓). Apagar mensagem apaga dos dois lados.
- Arquivos vão direto de um PC para o outro (hash BLAKE3 conferido). Imagens até
  12 MB aparecem no chat; o resto tem botão Baixar (vai para `Downloads/Carillon`).
  Arrastar arquivos para a janela também envia.
- Perfil com apelido e foto (recortada para 128×128).
- Modo privado (sem relay) nas Configurações.
- Porta UDP fixa por instalação, para códigos antigos continuarem valendo.

Dados: `~/.local/share/Carillon` (Linux) ou `%APPDATA%\Carillon` (Windows).
Variáveis para testes: `CARILLON_DATA_DIR`, `CARILLON_DOWNLOADS`, `CARILLON_NO_RELAY=1`,
`CARILLON_START_VIEW=dm|all|pending|add|settings`, `CARILLON_SCREENSHOT=arquivo.png`
(+ `CARILLON_SCREENSHOT_DELAY`, `CARILLON_EXIT_AFTER_SHOT=1`).

Amigo de teste sem interface:
`CARILLON_DATA_DIR=/tmp/bot cargo run -p carillon-core --example bot -- Sininho`
imprime o código; ele aceita pedidos e responde mensagens.

## Fase 0: `carillon-probe`

Teste de conexão em linha de comando: código, caminho direto/relay, latência,
pacotes no ritmo de voz (perda e jitter), vazão e chat. Validado entre Wi-Fi e
4G da TIM: atravessou o NAT da operadora e ficou direto.

```sh
carillon-probe host --nick Luis            # cria a sala e mostra o código
carillon-probe join CAR... --nick Amigo    # entra, roda os testes, abre o chat
carillon-probe host --no-relay             # sem relay e sem DNS da n0
```

| Modo | Descoberta | Fallback | Quem enxerga o quê |
|---|---|---|---|
| padrão | relays + DNS da n0 | relay (cifrado ponta a ponta) | o relay vê só IPs e volume |
| sem relay | só os endereços do código | nenhum | ninguém além dos dois PCs |

## Build

```sh
cargo test -p carillon-core
cargo build --release -p carillon                                   # Linux
XWIN_ACCEPT_LICENSE=1 cargo xwin build --release \
  --target x86_64-pc-windows-msvc -p carillon                       # Windows (cross)
```

Fontes: Inter (SIL OFL, `crates/carillon/assets/fonts`). Ícones: Lucide (ISC).
