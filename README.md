# Carillon

App de comunicação P2P no estilo Discord (amigos, servidores, chat, voz, vídeo,
tela e arquivos), 100% Rust, sem servidor central. Irmão do
[Belfry](https://github.com/ludoviciphilip/belfry).

## Fase 0: `carillon-probe`

Protótipo de linha de comando que valida a rede antes de construir o app:

- conexão por **código** (`CAR…`), sem trocar IP;
- caminho **direto** (hole punching IPv4/IPv6) ou via **relay**;
- latência (30 pings em stream QUIC);
- rajada no ritmo de voz (250 datagramas de 160 bytes a cada 20 ms): perda e jitter;
- vazão de download e upload (6 s cada);
- chat de texto em grupo (o host repassa para todos);
- relatório salvo dos dois lados (`carillon-relatorio-*.txt`, IPs mascarados).

### Uso

Duplo clique no executável abre um menu (apelido → entrar/criar sala).
Pela linha de comando:

```sh
carillon-probe host --nick Luis            # cria a sala e mostra o código
carillon-probe join CAR... --nick Amigo    # entra, roda os testes, abre o chat
carillon-probe host --no-relay             # sem relay e sem DNS da n0 (máxima privacidade)
```

`--relay-only` (oculto) força tudo pelo relay, para comparar.
`RUST_LOG=iroh=debug` liga os logs internos.

### Modos de rede

| Modo | Descoberta | Fallback | Quem enxerga o quê |
|---|---|---|---|
| padrão | relays + DNS da n0 | relay (cifrado ponta a ponta) | o relay vê só IPs e volume |
| `--no-relay` | só os endereços do código | nenhum | ninguém além dos dois PCs |

Sem relay, quem hospeda precisa ser alcançável: IPv6 global, porta aberta ou mesma LAN.

### Build

```sh
cargo build --release                                # Linux
cargo xwin build --release --target x86_64-pc-windows-msvc   # Windows (cross)
```
