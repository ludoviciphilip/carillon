# Carillon

App de comunicação P2P no estilo Discord (amigos, servidores, chat, voz, vídeo,
tela e arquivos), 100% Rust, sem servidor central. Irmão do
[Belfry](https://github.com/ludoviciphilip/belfry).

![Guilda](docs/guilda.png)

| Cargos e permissões | Conversa direta | Frase de recuperação |
|---|---|---|
| ![](docs/cargos.png) | ![](docs/conversa.png) | ![](docs/frase.png) |

## Instalar

| Sistema | Arquivo | |
|---|---|---|
| Windows 10/11 | [Carillon-Setup.exe](https://github.com/ludoviciphilip/carillon/releases/latest/download/Carillon-Setup.exe) | instala só para o usuário, sem administrador; atalhos e "iniciar com o Windows" opcional |
| Linux (qualquer distro) | [Carillon-x86_64.AppImage](https://github.com/ludoviciphilip/carillon/releases/latest/download/Carillon-x86_64.AppImage) | `chmod +x` e rodar; se atualiza sozinho |
| Ubuntu, Mint, Debian, Pop!_OS | `carillon_<versão>_amd64.deb` em [Releases](https://github.com/ludoviciphilip/carillon/releases/latest) | `sudo apt install ./carillon_*.deb` |
| Arch, CachyOS, Manjaro | `carillon-bin-<versão>-1-x86_64.pkg.tar.zst` | `sudo pacman -U carillon-bin-*.pkg.tar.zst` |

Também tem o `.exe` portátil (zip) e um `.tar.gz` com o binário. O binário Linux é
compilado no Ubuntu 22.04 (glibc 2.35): roda em Ubuntu 22.04+, Mint 21+, Debian 12+,
Fedora 36+ e derivados do Arch. Precisa de PipeWire e ALSA (presentes em qualquer
desktop atual).

Atualizações: o instalador do Windows e o AppImage se atualizam sozinhos (com
assinatura conferida). Os pacotes `.deb`/Arch avisam da versão nova e se atualizam
pelo gerenciador de pacotes.

Bandeja: ao fechar a janela, o Carillon pergunta se fecha de vez ou fica na bandeja do
sistema recebendo mensagens e chamadas (no Linux, via StatusNotifierItem: KDE, GNOME
com extensão AppIndicator, Waybar, Quickshell...). Só uma cópia abre por vez: abrir de
novo traz a janela da que já está rodando.

```
crates/
  carillon/         app (interface Iced)
  carillon-core/    rede P2P (iroh), protocolo, SQLite, arquivos
  carillon-voice/   voz: microfone/saída (cpal), Opus 100% Rust, RNNoise, mixagem
  carillon-screen/  tela: captura (portal+PipeWire / Windows.Graphics.Capture), H.264 (OpenH264)
packaging/
  windows/carillon.nsi   instalador (NSIS; makensis do Debian roda no Linux)
  linux/Containerfile    Ubuntu 22.04 para o binário portátil (build-portable.sh)
  linux/build.py         AppImage, .deb, pacote do Arch e .tar.gz
  carillon-probe/   fase 0: teste de conexão em linha de comando
scripts/
  seed-demo.sh      cria amigos-robô e dados de exemplo
  shots.sh          capturas automáticas da interface
  voice-e2e.sh      dois robôs numa chamada de verdade; confere o áudio que chegou
  voice-shots.sh    capturas da voz (canal, chamada, chamada chegando)
  screen-e2e.sh     robô transmite 1080p para outro pela rede; conta os quadros decodificados
  screen-shots.sh   capturas do compartilhamento de tela
  screen-flicker.sh mede se a tela assistida pisca (capturas em série do palco)
```

## Contas: frase de recuperação + aparelhos

Sem servidor, a conta é uma chave. Desde o protocolo `carillon/2`:

- **Conta** = chave mestra derivada de uma frase BIP39 de 24 palavras. A mestra
  **nunca é gravada no disco**: só existe enquanto a frase é digitada.
  O ID da conta (chave pública) é o que os amigos guardam.
- **Aparelho** = chave do iroh (`identity.key`), com um certificado
  (`account.bin`) assinado pela mestra: "este aparelho é da conta X".
  Todo Hello leva o certificado e é verificado.
- **PC novo / formatado**: digita a frase, adiciona um amigo pelo código; ele
  reconhece a conta (sem novo aceite) e devolve o histórico da conversa.
- **Revogar outros aparelhos** (pede a frase): assina um aviso "certificados
  anteriores a agora não valem". Ele se espalha pelos amigos, que derrubam e
  recusam os aparelhos antigos — perdido, roubado ou clonado.
- **Clone detectado**: cada execução manda um nonce; duas cópias do mesmo
  aparelho online ao mesmo tempo geram alerta dos dois lados.
- **Backup `.carillon`**: amigos, conversas e a chave do aparelho, cifrados com
  senha (Argon2id + XChaCha20-Poly1305). Restaurar = o aparelho se muda de PC.
- Instalações da fase 1 (sem conta) ganham a frase na primeira abertura; as
  amizades antigas (guardadas pela chave do aparelho) migram para a conta
  quando o amigo conecta.

## Guildas (fase 2)

Os "servidores" do Discord, sem servidor nenhum:

- Uma guilda é um **registro de eventos assinados** que todo membro guarda inteiro e
  repassa para os outros (inundação com deduplicação + anti-entropia a cada 15 s).
- O ID da guilda é o hash do evento de fundação: ninguém forja outra com o mesmo ID nem
  troca o dono.
- Estado (canais, cargos, membros, convites, banimentos) = eventos de controle aplicados
  em ordem determinística `(ts, aparelho, seq)`; cada um só vale se o autor tinha
  permissão naquele ponto. Mesmos eventos ⇒ mesmo estado em todo PC.
- Cada aparelho numera seus eventos; sincronizar = trocar "até onde tenho de cada
  aparelho" e mandar o resto. Ex-membros recebem só eventos de controle (ficam sabendo
  que foram expulsos), nunca mensagens novas.
- Convite `SRV…`: ID da guilda + convite + endereços de quem convidou (e de outros membros
  online). Qualquer membro online atende quem chega.
- Cargos com hierarquia (só se mexe em quem está abaixo), 12 permissões, @todos.
  Moderação: apagar mensagem, expulsar, banir (opcionalmente apagando as mensagens),
  desbanir, revogar convites. Registro de auditoria assinado.
- Nome de usuário por guilda (`@luisteste`), calculado do registro (igual em todo PC, fixo
  desde a entrada); menções usam ele.
- Arquivos em canais: baixados de quem tiver (autor primeiro, depois outros membros).
- Limite honesto: apagar/banir obriga clientes honestos; uma cópia modificada pode
  guardar o que quiser, só não consegue forjar eventos.

## Voz (fase 3)

| Canal de voz | Chamada direta | Chamada chegando |
|---|---|---|
| ![](docs/voz.png) | ![](docs/chamada.png) | ![](docs/tocando.png) |

- **Chamadas diretas** com amigos (toca do outro lado com um carrilhão sintetizado;
  atender, recusar, 40 s sem resposta = "ninguém atendeu") e **canais de voz** nas guildas
  (entra com um clique, vê quem está e quem está falando).
- Áudio: 48 kHz mono, quadros de 20 ms, **Opus** via [`opus1`](https://crates.io/crates/opus1)
  (porta do libopus 1.6 em Rust puro, sem C: compila para Windows sem CMake) a 32 kbps,
  com FEC embutido (recupera um pacote perdido) e PLC.
- **Supressão de ruído** RNNoise ([`nnnoiseless`](https://crates.io/crates/nnnoiseless)) e
  porta de ruído: só transmite quando você fala (economiza banda e não manda chiado).
- Buffer de jitter por pessoa (junta 60 ms antes de tocar, teto de 200 ms), mixagem com volume por pessoa
  (clique em alguém na chamada: 0–200%, salvo localmente),
  mudo/surdo visíveis para todos.
- Transporte: **datagramas QUIC** na mesma conexão do iroh (já cifrada, já com hole
  punching). Nada de retransmissão: voz atrasada não serve. Cada pacote carrega o ID da
  sala, e só quem está na sala recebe.
- Mesh: cada um manda para cada um. Bom até ~10 pessoas por sala; acima disso, o plano é
  eleger um membro como repetidor.

## Compartilhamento de tela (fase 4)

| Assistindo | Escolher qualidade | Transmitindo |
|---|---|---|
| ![](docs/tela.png) | ![](docs/tela-qualidade.png) | ![](docs/tela-transmitindo.png) |

- Em qualquer chamada direta ou canal de voz: botão de tela → qualidade (720p30, 1080p30,
  1080p60, 1440p30) → o **seletor do próprio sistema** (portal xdg + PipeWire no Linux,
  Windows.Graphics.Capture no Windows) escolhe tela ou janela.
- Quem está transmitindo ganha o selo **AO VIVO** na sala; só recebe a imagem quem clica em
  **Assistir** (palco no lugar da conversa, com tela cheia). Ninguém gasta banda à toa.
- Vídeo **H.264** com o [OpenH264](https://github.com/cisco/openh264) da Cisco (C++, compilado
  junto, nada para instalar) em modo de conteúdo de tela. A captura é reduzida com média de
  caixa (texto continua legível) antes de codificar.
- Transporte: cada quadro num **stream QUIC unidirecional** próprio, só para quem assiste.
  Cada quadro diz de qual depende; quem recebe entrega na ordem e, se faltar algum, pede um
  quadro-chave. Quem entra agora recebe um quadro-chave na hora.
- Controle de congestão por espectador: com mais de 4 quadros na rua para alguém, pula para
  ele até o próximo quadro-chave e o transmissor baixa primeiro os fps, depois a taxa de bits;
  quando melhora, sobe de novo.
- Permissão: transmitir num canal de guilda exige "Falar e transmitir".
- No Linux o app usa a `libpipewire` do sistema (presente em qualquer desktop atual).

## Câmera e som da tela (fase 5)

![](docs/camera.png)

- **Câmera**: botão no painel de voz ou na barra da sala. V4L2 no Linux, Media Foundation no
  Windows (via [nokhwa](https://github.com/l1npengtul/nokhwa)); MJPEG/YUYV/NV12 viram RGBA e
  seguem o mesmo caminho da tela, em 720p30 com H.264 no modo "câmera" (~1,2 Mbps). A câmera
  usada fica em Configurações › Voz e áudio.
- Câmeras são leves, então quem está na sala **vê todas automaticamente**: a sala de voz da
  guilda vira uma grade com a câmera (ou o avatar) de cada um, o anel verde de quem fala e as
  telas ao vivo. Na chamada direta, a faixa da chamada mostra as câmeras no lugar dos avatares.
- **Som da tela**: ao compartilhar, a caixa "Compartilhar o som do computador" manda junto o
  som de jogos, vídeos e música, **sem o som do próprio Carillon** (ninguém ouve a própria voz
  de volta). No Linux, cada aplicativo que toca som é capturado pelo PipeWire (os que começam
  depois entram sozinhos); no Windows, captura de loopback excluindo o processo (Windows 10
  2004+). Vai em Opus 64 kbps no modo música, por datagramas, só para quem assiste, e tem
  volume próprio no palco.
- Câmera e tela são transmissões separadas (dá para ter as duas ao mesmo tempo) e versões
  antigas simplesmente ignoram a câmera.

## Cancelamento de eco e assistir junto (fase 6)

![](docs/assistir-junto.png)

- **Cancelamento de eco**: quem usa caixa de som em vez de fone não devolve mais a voz dos
  outros. É o AEC3 do WebRTC portado para Rust puro ([sonora](https://github.com/dignifiedquire/sonora)):
  recebe o que vai sair na caixa (vozes, som da tela e do vídeo) e tira isso do microfone,
  estimando o atraso sozinho. Num teste com o som saindo por um dispositivo e voltando pelo
  microfone, o eco caiu 38 dB. Ligado por padrão (Configurações › Voz e áudio).
- **Assistir junto (YouTube)**: botão "Vídeo" no painel de voz → cole o link. **Cada um baixa e
  toca o vídeo no próprio PC** (até 1080p, nada passa pela conexão dos amigos); a sala só
  combina qual vídeo, tocando/pausado e em que ponto. Qualquer um pode pausar, pular ±10 s ou
  arrastar a barra, e vale para todos; quem chega depois entra no ponto certo.
  - Sem navegador embutido: um cliente próprio da API interna do YouTube (`innertube.rs`,
    cliente `VISIONOS`, sem JavaScript nem PO token) acha as faixas (DASH), o vídeo H.264 é
    decodificado pelo mesmo OpenH264 da tela e o áudio Opus entra no mixer da voz (com volume
    próprio, e o cancelamento de eco também tira o som do vídeo do microfone).
  - Protocolo: `Wire::Party2 { room, rev, by, state }`; vale a maior revisão (desempate pela
    conta), a posição é corrigida por metade do RTT. Para vídeos também vai o `Wire::Party`
    antigo, que as versões 0.8/0.9 entendem.

## Atividades: ouvir música junto e fila (fase 8)

| Ouvindo junto | Buscar |
|---|---|
| ![](docs/ouvir-junto.png) | ![](docs/atividades.png) |

- A atividade abre **no topo**, com o chat ou a sala embaixo (dá para continuar conversando e
  trocar de canal); **Expandir** ocupa a área toda.
- Botão **Atividades** no painel de voz: busca no **YouTube Music** (músicas) ou no YouTube
  (vídeos), ou cola um link. ▶ toca agora; **+** põe na fila.
- **Ouvir junto**: todo mundo na sala ouve, cada um no próprio PC (só o áudio Opus, nada de
  vídeo), em sincronia. Um mini player fica no painel de voz (capa, pausar, próxima) e a tela
  da música mostra a capa, a barra e a fila. "Sair" para de tocar só para você.
- **Fila** (música e vídeo): qualquer um adiciona, sobe, tira ou pula. Quando a faixa acaba, a
  próxima começa sozinha para todos (quem perceber primeiro avança; a revisão maior vale).
  Até 100 itens.

## Mensagens: várias linhas, emojis e GIFs (fase 9)

| Emojis | Várias linhas e GIF animado |
|---|---|
| ![](docs/emojis.png) | ![](docs/mensagens.png) |

- **Várias linhas**: Enter envia, **Shift+Enter** quebra a linha (a caixa cresce até ~10 linhas).
- **Emojis**: botão 🙂 na caixa de mensagem (categorias, busca em português ou inglês, recentes) e
  **atalhos** `:nome:` com sugestões enquanto você digita (`:fire` → 🔥; Enter escolhe a primeira).
- **GIFs sem depender de ninguém**: copie um GIF em qualquer site (a imagem ou o link — Tenor,
  Giphy, ou qualquer `.gif`) e cole com **Ctrl+V**. O Carillon baixa o GIF original (a imagem
  copiada do navegador é só o primeiro quadro; o endereço vem junto no HTML da área de
  transferência; nas páginas do Tenor/Giphy usa o `og:image`), anexa e **guarda na sua coleção**
  (botão GIF). Mandar só um link de GIF também envia o GIF em si. O GIF vai **como arquivo** pela
  conexão direta. ⭐ Favoritar guarda GIFs recebidos. (Busca na KLIPY só se houver uma chave em
  `CARILLON_KLIPY_KEY`.)
- **Fotos de perfil e ícones de guilda em GIF** continuam animados (reduzidos para até 128 px e
  256 KB; versões antigas mostram o primeiro quadro).
- GIFs **animam** no chat: os quadros (até 360 px, 200 quadros) são decodificados uma vez e
  reservados na placa de vídeo; no máximo 16 animações ao mesmo tempo, e as que saem da tela são
  liberadas.

## Celular como microfone, alto-falante e câmera (fase 7)

| No computador | No celular |
|---|---|
| ![](docs/celular-qr.png) | <img src="docs/celular-pagina.png" width="260"> |

- Configurações › **Celular** → ligar → aponte a câmera do celular para o QR. Sem app: é uma
  página que o próprio Carillon serve, **só na rede local**.
- O navegador só libera microfone e câmera em página segura, então o Carillon gera um
  certificado próprio (e guarda: o aviso "conexão não é particular" aparece uma vez por
  celular). O QR leva um código secreto; sem ele o servidor recusa. "Gerar novo código" corta
  quem tinha o antigo.
- Do lado do computador tudo vira **dispositivo virtual**: "Celular (microfone)",
  "Celular (alto-falante)" e "Celular (câmera)" aparecem nas listas de sempre.
  - Microfone: PCM 48 kHz por WebSocket (AudioWorklet), entra no motor de voz como qualquer
    microfone (supressão de ruído, cancelamento de eco).
  - Alto-falante: o mixer da voz manda 20 ms a cada 20 ms; a página toca com ~100 ms de folga.
  - Câmera: JPEG 1280×720 até 30 fps, decodificado e transmitido pelo mesmo caminho da webcam.
- Servidor: `axum` + `axum-server` (rustls/ring), certificado com `rcgen`, QR com `qrcode`.
- A página precisa ficar aberta e a tela ligada (ela pede para a tela não apagar).

## Atualização automática

Ao abrir (e a cada 6 h) o app baixa `releases/latest/download/latest.json` e
`latest.json.sig`. O manifesto só vale se a assinatura ed25519 bater com a chave
de release embutida (`carillon-core/src/release.rs`); o binário só é instalado se
o SHA-256 bater com o do manifesto. Então nem o GitHub nem alguém no meio do
caminho consegue empurrar um executável adulterado. O executável é trocado no
lugar (funciona com o app aberto, inclusive no Windows) e a versão nova entra ao
reabrir. Pode ser desligado nas Configurações. Builds de desenvolvimento não se
atualizam (`CARILLON_UPDATE_URL` liga para testes, `file://` aceito).

Publicar: `bash scripts/release.sh <versão> notas.txt` (a chave privada fica em
`~/.config/carillon/release.key`, fora do repositório).

## Segurança e privacidade

- **Em trânsito**: tudo (mensagens, arquivos, voz, tela) vai por QUIC/TLS 1.3 entre os
  aparelhos, autenticado pelas chaves Ed25519 de cada um. O relay só repassa bytes cifrados.
- **No disco**: o banco local é cifrado com **SQLCipher** (AES-256, compilado com
  libtomcrypt, sem OpenSSL). A chave é aleatória e fica protegida pelo **DPAPI** no
  Windows ou no **chaveiro do sistema** (Secret Service) no Linux; sem chaveiro, num
  arquivo `db.key` só do seu usuário. Bancos antigos são cifrados sozinhos na primeira
  abertura. O backup `.carillon` leva o banco aberto, mas cifrado inteiro com a sua senha.
- **IP**: amigos e membros das guildas veem o seu IP quando conectam direto (é como o
  P2P funciona). **Esconder meu IP** (Configurações) desliga os caminhos diretos: tudo
  passa pelo relay, e os outros só veem o relay.
- **Portas**: uma porta UDP só, sem abrir nada no firewall (furo de NAT). O pedido de
  porta ao roteador (UPnP/NAT-PMP/PCP) vem **desligado**; dá para ligar nas Configurações.

| Modo | Quem vê seu IP | Atraso |
|---|---|---|
| padrão | amigos/membros conectados direto; o relay, se precisar dele | menor |
| esconder meu IP | só o relay | +20–80 ms |
| sem relay | só os amigos (e nada passa por terceiros) | menor, mas conecta menos |


### Guilda pelo relay do dono

O dono de uma guilda pode ligar, em **Configurações da guilda → Rede e privacidade**, o modo relay: todo o tráfego entre membros (mensagens, voz, tela, câmera, arquivos) passa pelo PC do dono e de até 8 membros que ele escolher.

- Cada membro só vê o IP dos relays; membros comuns não conectam direto entre si.
- O túnel é autenticado de ponta a ponta (cada lado assina um desafio com a chave do aparelho), então o relay não consegue se passar por ninguém.
- Quem transmite voz ou tela manda uma cópia só por relay, e o relay distribui: salas grandes ficam mais leves para quem fala.
- A configuração é pública: todos os membros veem o selo "Via relay" no topo e quem são os relays.
- Se o dono liberar, a guilda volta ao P2P direto quando nenhum relay está online há 30 s; senão, espera um relay voltar.
- Os relays veem o conteúdo da guilda (como qualquer membro). Para esconder seu IP de todo mundo, combine com "Esconder meu IP".

## Fase 1: amigos, mensagens e arquivos

- Amizade por código `CAR…` (aparelho + conta + endereços + apelido). Pedido → aceitar/recusar.
  Se os dois se adicionam, vira amizade direto.
- Uma conexão QUIC por amigo; presença online/offline, "digitando…", caminho
  (P2P direto ou relay) e latência no topo da conversa.
- Mensagens guardadas só nos dois PCs (SQLite cifrado com SQLCipher). Quem está offline recebe quando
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
