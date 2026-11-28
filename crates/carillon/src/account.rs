//! Criar conta, entrar com a frase ou restaurar backup (tela cheia, em passos).

use std::path::PathBuf;

use carillon_core::{Node, check_positions, new_phrase, normalize_phrase};
use iced::{
    Alignment, Element, Length, Task, alignment,
    widget::{Column, button, column, container, image, row, space, text, text_input, toggler},
};

use crate::{
    Msg,
    style::*,
    ui::{self, BOLD, ICONS, MEDIUM, SEMIBOLD, icon},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Escolha: criar / frase / backup. Na migração: explica a novidade.
    Welcome,
    Profile,
    ShowPhrase,
    ConfirmPhrase,
    Restore,
    Import,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    New,
    Phrase,
    Backup,
}

#[derive(Debug, Clone)]
pub enum AcctMsg {
    Choose(Path),
    Next,
    Back,
    Nick(String),
    Written(bool),
    Answer(usize, String),
    RestoreText(String),
    RevokeOthers(bool),
    PickBackup,
    BackupPicked(Option<PathBuf>),
    Password(String),
    Imported(Result<(), String>),
}

pub struct AccountFlow {
    pub step: Step,
    pub path: Path,
    /// Já usava o app sem conta (fase 1): pula o perfil.
    pub migrating: bool,
    pub nick: String,
    pub avatar: Option<Vec<u8>>,
    pub avatar_handle: Option<image::Handle>,
    phrase: String,
    written: bool,
    positions: [usize; 3],
    answers: [String; 3],
    restore: String,
    revoke_others: bool,
    backup: Option<PathBuf>,
    password: String,
    busy: bool,
    pub error: Option<String>,
}

pub enum Outcome {
    Stay(Task<Msg>),
    /// Conta pronta: fecha o fluxo.
    Done(String),
    /// Backup importado: o app reabre para trocar de identidade.
    Relaunch,
}

impl AccountFlow {
    pub fn new(migrating: bool, nick: String, avatar_handle: Option<image::Handle>) -> Self {
        AccountFlow {
            step: Step::Welcome,
            path: Path::New,
            migrating,
            nick,
            avatar: None,
            avatar_handle,
            phrase: String::new(),
            written: false,
            positions: [1, 2, 3],
            answers: Default::default(),
            restore: String::new(),
            revoke_others: false,
            backup: None,
            password: String::new(),
            busy: false,
            error: None,
        }
    }

    /// Só para capturas de tela automáticas (`CARILLON_START_VIEW=acct-…`).
    pub fn jump(&mut self, to: &str) {
        self.nick = if self.nick.is_empty() { "Luis".into() } else { self.nick.clone() };
        match to {
            "profile" => self.step = Step::Profile,
            "phrase" => self.step = self.start_phrase(),
            "confirm" => {
                self.start_phrase();
                self.positions = [3, 11, 20];
                self.answers = ["".into(), self.words()[10].to_string(), "".into()];
                self.step = Step::ConfirmPhrase;
            }
            "restore" => {
                self.path = Path::Phrase;
                self.restore = new_phrase().split(' ').take(17).collect::<Vec<_>>().join(" ");
                self.step = Step::Restore;
            }
            "import" => {
                self.path = Path::Backup;
                self.backup = Some("carillon-2026-11-28.carillon".into());
                self.step = Step::Import;
            }
            _ => {}
        }
    }

    fn words(&self) -> Vec<&str> {
        self.phrase.split(' ').collect()
    }

    pub fn update(&mut self, m: AcctMsg, node: &Node) -> Outcome {
        self.error = None;
        match m {
            AcctMsg::Choose(p) => {
                self.path = p;
                self.step = match (p, self.migrating) {
                    (Path::Backup, _) => Step::Import,
                    (Path::New, true) => self.start_phrase(),
                    (Path::Phrase, true) => Step::Restore,
                    (_, false) => Step::Profile,
                };
            }
            AcctMsg::Back => {
                self.step = match self.step {
                    Step::Profile | Step::Import => Step::Welcome,
                    Step::ShowPhrase if self.migrating => Step::Welcome,
                    Step::ShowPhrase => Step::Profile,
                    Step::ConfirmPhrase => Step::ShowPhrase,
                    Step::Restore if self.migrating => Step::Welcome,
                    Step::Restore => Step::Profile,
                    Step::Welcome => Step::Welcome,
                };
            }
            AcctMsg::Next => match self.step {
                Step::Welcome => {}
                Step::Profile => {
                    if self.nick.trim().is_empty() {
                        self.error = Some("Escolha um apelido.".into());
                    } else {
                        self.step = match self.path {
                            Path::Phrase => Step::Restore,
                            _ => self.start_phrase(),
                        };
                    }
                }
                Step::ShowPhrase => {
                    if self.written {
                        self.positions = check_positions();
                        self.answers = Default::default();
                        self.step = Step::ConfirmPhrase;
                    }
                }
                Step::ConfirmPhrase => {
                    let words = self.words();
                    let ok = self.positions.iter().zip(&self.answers).all(|(p, a)| {
                        normalize_phrase(a) == words[p - 1]
                    });
                    if !ok {
                        self.error = Some("Alguma palavra não confere. Volte e confira o que anotou.".into());
                        return Outcome::Stay(Task::none());
                    }
                    return self.finish(node, &self.phrase.clone(), false);
                }
                Step::Restore => {
                    let phrase = self.restore.clone();
                    return self.finish(node, &phrase, self.revoke_others);
                }
                Step::Import => {
                    let Some(path) = self.backup.clone() else {
                        self.error = Some("Escolha o arquivo .carillon.".into());
                        return Outcome::Stay(Task::none());
                    };
                    self.busy = true;
                    let (pw, dir) = (self.password.clone(), node.data_dir().to_path_buf());
                    return Outcome::Stay(
                        Task::future(async move {
                            tokio::task::spawn_blocking(move || {
                                carillon_core::backup::import(&path, &pw, &dir).map_err(|e| format!("{e:#}"))
                            })
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                        })
                        .map(|r| Msg::Acct(AcctMsg::Imported(r))),
                    );
                }
            },
            AcctMsg::Nick(s) => self.nick = s.chars().take(32).collect(),
            AcctMsg::Written(v) => self.written = v,
            AcctMsg::Answer(i, s) => {
                if let Some(a) = self.answers.get_mut(i) {
                    *a = s;
                }
            }
            AcctMsg::RestoreText(s) => self.restore = s,
            AcctMsg::RevokeOthers(v) => self.revoke_others = v,
            AcctMsg::PickBackup => {
                return Outcome::Stay(
                    Task::future(async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Escolher backup do Carillon")
                            .add_filter("Backup do Carillon", &["carillon"])
                            .pick_file()
                            .await
                            .map(|f| f.path().to_path_buf())
                    })
                    .map(|p| Msg::Acct(AcctMsg::BackupPicked(p))),
                );
            }
            AcctMsg::BackupPicked(p) => {
                if p.is_some() {
                    self.backup = p;
                }
            }
            AcctMsg::Password(s) => self.password = s,
            AcctMsg::Imported(r) => {
                self.busy = false;
                match r {
                    Ok(()) => return Outcome::Relaunch,
                    Err(e) => self.error = Some(e),
                }
            }
        }
        Outcome::Stay(Task::none())
    }

    fn start_phrase(&mut self) -> Step {
        if self.phrase.is_empty() {
            self.phrase = new_phrase();
        }
        self.written = false;
        Step::ShowPhrase
    }

    fn finish(&mut self, node: &Node, phrase: &str, revoke: bool) -> Outcome {
        if let Err(e) = node.create_account(phrase, revoke) {
            self.error = Some(format!("{e:#}"));
            return Outcome::Stay(Task::none());
        }
        if !self.migrating
            && let Err(e) = node.set_profile(&self.nick, self.avatar.clone())
        {
            self.error = Some(format!("{e:#}"));
            return Outcome::Stay(Task::none());
        }
        let _ = node.set_onboarded();
        self.phrase.clear();
        self.restore.clear();
        Outcome::Done(match (self.path, self.migrating) {
            (Path::Phrase, _) => "Conta restaurada! Adicione seus amigos pelo código: eles reconhecem você e o histórico volta sozinho.".into(),
            (_, true) => "Pronto: sua conta agora é protegida pela frase. Seus amigos são migrados quando conectarem.".into(),
            _ => "Conta criada. Bem-vindo ao Carillon!".into(),
        })
    }

    // ------------------------------------------------------------ view

    pub fn view<'a>(&'a self, node: &'a Node) -> Element<'a, Msg> {
        let body: Element<'a, Msg> = match self.step {
            Step::Welcome => self.welcome(),
            Step::Profile => self.profile(node),
            Step::ShowPhrase => self.show_phrase(),
            Step::ConfirmPhrase => self.confirm(),
            Step::Restore => self.restore_view(),
            Step::Import => self.import_view(),
        };
        let err: Element<_> = match &self.error {
            Some(e) => container(text(e.clone()).size(13).color(BAD)).padding([2, 0]).into(),
            None => space().into(),
        };
        container(column![body, err].spacing(10)).padding(28).width(600).style(modal_card).into()
    }

    fn nav<'a>(&self, next_label: &'a str, can_next: bool, back: bool) -> Element<'a, Msg> {
        let mut r = row![].spacing(10).align_y(Alignment::Center);
        if back {
            r = r.push(
                button(text("Voltar").size(14))
                    .padding([10, 16])
                    .style(btn_secondary)
                    .on_press(Msg::Acct(AcctMsg::Back)),
            );
        }
        r = r.push(space::horizontal());
        r = r.push(
            button(text(if self.busy { "Aguarde…" } else { next_label }).size(15).font(SEMIBOLD))
                .padding([10, 22])
                .style(btn_primary)
                .on_press_maybe((can_next && !self.busy).then_some(Msg::Acct(AcctMsg::Next))),
        );
        r.into()
    }

    fn header<'a>(title: &'a str, sub: String) -> Element<'a, Msg> {
        column![text(title).size(22).font(BOLD), text(sub).size(14).color(MUTED)].spacing(6).into()
    }

    fn welcome(&self) -> Element<'_, Msg> {
        let option = |ic: &iced::widget::svg::Handle, title: &'static str, sub: &'static str, p: Path, primary: bool| {
            button(
                row![
                    container(icon(ic, 22.0, if primary { ACCENT_INK } else { ACCENT })).padding(10).style(
                        move |_: &iced::Theme| container::Style {
                            background: Some(if primary { ACCENT } else { FILE_ICON_BG }.into()),
                            border: iced::border::rounded(10),
                            ..Default::default()
                        }
                    ),
                    column![text(title).size(15).font(SEMIBOLD).color(TEXT), text(sub).size(12).color(MUTED)]
                        .spacing(2)
                        .width(Length::Fill),
                ]
                .spacing(14)
                .align_y(Alignment::Center),
            )
            .padding(14)
            .width(Length::Fill)
            .style(move |t, s| {
                let mut st = btn_secondary(t, s);
                if primary {
                    st.border.color = iced::Color { a: 0.5, ..ACCENT };
                }
                st
            })
            .on_press(Msg::Acct(AcctMsg::Choose(p)))
        };
        if self.migrating {
            return column![
                container(ui::logo(64.0)).center_x(Length::Fill),
                Self::header(
                    "Sua conta ganhou uma frase de recuperação",
                    "Até agora, sua conta era um arquivo neste PC: formatou, perdeu. A partir desta versão ela nasce de 24 palavras que só você conhece. Com elas você recupera a conta em qualquer PC e expulsa cópias roubadas.".into()
                ),
                option(&ICONS.pencil, "Gerar minha frase", "Seus amigos e conversas continuam aqui", Path::New, true),
                option(&ICONS.search, "Já tenho uma frase", "Usar uma conta que já existe", Path::Phrase, false),
            ]
            .spacing(16)
            .into();
        }
        column![
            container(ui::logo(72.0)).center_x(Length::Fill),
            column![
                text("Bem-vindo ao Carillon").size(26).font(BOLD),
                text("Conversas, chamadas de voz e arquivos, direto entre PCs. Sem servidor central e sem senha: sua conta é uma chave que só você tem.")
                    .size(14)
                    .color(MUTED)
                    .align_x(alignment::Horizontal::Center),
            ]
            .spacing(6)
            .align_x(Alignment::Center),
            option(&ICONS.user_plus, "Criar conta nova", "Primeira vez no Carillon", Path::New, true),
            option(&ICONS.pencil, "Entrar com minha frase", "Tenho as 24 palavras (PC novo ou formatado)", Path::Phrase, false),
            option(&ICONS.download, "Restaurar um backup", "Tenho um arquivo .carillon e a senha dele", Path::Backup, false),
        ]
        .spacing(14)
        .into()
    }

    fn profile<'a>(&'a self, node: &'a Node) -> Element<'a, Msg> {
        let av = ui::avatar(
            self.avatar_handle.as_ref(),
            if self.nick.is_empty() { "?" } else { &self.nick },
            &node.id(),
            84.0,
        );
        column![
            Self::header("Como seus amigos vão te ver", "Dá para mudar depois nas Configurações.".into()),
            row![
                av,
                column![
                    text_input("Seu apelido", &self.nick)
                        .on_input(|s| Msg::Acct(AcctMsg::Nick(s)))
                        .on_submit(Msg::Acct(AcctMsg::Next))
                        .padding([11, 13])
                        .size(15)
                        .style(input),
                    row![
                        button(
                            text(if self.avatar_handle.is_some() { "Trocar foto" } else { "Escolher foto" })
                                .size(13)
                                .font(MEDIUM)
                        )
                        .padding([7, 12])
                        .style(btn_secondary)
                        .on_press(Msg::PickAvatar),
                        text("Opcional").size(12).color(FAINT),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                ]
                .spacing(10)
                .width(Length::Fill),
            ]
            .spacing(18)
            .align_y(Alignment::Center),
            self.nav("Continuar", !self.nick.trim().is_empty(), true),
        ]
        .spacing(20)
        .into()
    }

    fn show_phrase(&self) -> Element<'_, Msg> {
        let words = self.words();
        let mut grid = Column::new().spacing(8);
        for r in 0..6 {
            let mut line = row![].spacing(8);
            for c in 0..4 {
                let i = r * 4 + c;
                line = line.push(
                    container(
                        row![
                            text(format!("{:>2}", i + 1)).size(12).color(FAINT).font(ui::INTER),
                            text(words.get(i).copied().unwrap_or("")).size(15).font(SEMIBOLD).color(ACCENT2),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(panel(CODE_BG, 8.0)),
                );
            }
            grid = grid.push(line);
        }
        column![
            Self::header(
                "Sua frase de recuperação",
                "Anote as 24 palavras em papel, na ordem, e guarde num lugar seguro. Ela é a sua conta: quem tiver a frase vira você, e sem ela não há como recuperar a conta se você perder este PC.".into()
            ),
            grid,
            container(
                row![
                    icon(&ICONS.bell, 16.0, WARN),
                    text("Não tire print, não mande para ninguém, não salve na nuvem. O Carillon nunca vai pedir sua frase fora deste app.")
                        .size(12)
                        .color(WARN),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(chip(WARN)),
            row![
                toggler(self.written).on_toggle(|v| Msg::Acct(AcctMsg::Written(v))).size(20),
                text("Anotei as 24 palavras").size(14),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            self.nav("Continuar", self.written, true),
        ]
        .spacing(16)
        .into()
    }

    fn confirm(&self) -> Element<'_, Msg> {
        let mut fields = row![].spacing(10);
        for (i, p) in self.positions.iter().enumerate() {
            fields = fields.push(
                column![
                    text(format!("Palavra nº {p}")).size(12).font(SEMIBOLD).color(FAINT),
                    text_input("", &self.answers[i])
                        .on_input(move |s| Msg::Acct(AcctMsg::Answer(i, s)))
                        .on_submit(Msg::Acct(AcctMsg::Next))
                        .padding([10, 12])
                        .size(15)
                        .style(input),
                ]
                .spacing(6)
                .width(Length::Fill),
            );
        }
        let filled = self.answers.iter().all(|a| !a.trim().is_empty());
        column![
            Self::header("Confira o que você anotou", "Digite estas três palavras da sua frase.".into()),
            fields,
            self.nav("Criar minha conta", filled, true),
        ]
        .spacing(20)
        .into()
    }

    fn restore_view(&self) -> Element<'_, Msg> {
        let n = normalize_phrase(&self.restore).split(' ').filter(|w| !w.is_empty()).count();
        column![
            Self::header(
                "Entrar com sua frase",
                "Digite as 24 palavras na ordem, separadas por espaço. Este PC vira um aparelho da sua conta.".into()
            ),
            text_input("palavra1 palavra2 palavra3 …", &self.restore)
                .on_input(|s| Msg::Acct(AcctMsg::RestoreText(s)))
                .on_submit(Msg::Acct(AcctMsg::Next))
                .padding([12, 14])
                .size(15)
                .style(input),
            text(format!("{n} de 24 palavras")).size(12).color(if n == 24 { GOOD } else { FAINT }),
            container(
                row![
                    column![
                        text("Revogar meus outros aparelhos").size(14).font(SEMIBOLD),
                        text("Use se você perdeu um PC, ele foi roubado ou alguém copiou sua conta. Os PCs antigos param de funcionar até alguém digitar a frase neles de novo.")
                            .size(12)
                            .color(MUTED),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    toggler(self.revoke_others).on_toggle(|v| Msg::Acct(AcctMsg::RevokeOthers(v))).size(20),
                ]
                .spacing(14)
                .align_y(Alignment::Center),
            )
            .padding(14)
            .style(card),
            self.nav("Entrar", n == 24, true),
        ]
        .spacing(14)
        .into()
    }

    fn import_view(&self) -> Element<'_, Msg> {
        let file = self
            .backup
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "nenhum arquivo escolhido".into());
        column![
            Self::header(
                "Restaurar backup",
                "O backup traz seus amigos, conversas e a identidade deste aparelho. Depois de restaurar, o Carillon reabre sozinho.".into()
            ),
            row![
                button(row![icon(&ICONS.file, 16.0, TEXT), text("Escolher arquivo").size(14)].spacing(8).align_y(Alignment::Center))
                    .padding([10, 14])
                    .style(btn_secondary)
                    .on_press(Msg::Acct(AcctMsg::PickBackup)),
                text(file).size(13).color(if self.backup.is_some() { ACCENT2 } else { FAINT }),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            text_input("Senha do backup", &self.password)
                .secure(true)
                .on_input(|s| Msg::Acct(AcctMsg::Password(s)))
                .on_submit(Msg::Acct(AcctMsg::Next))
                .padding([11, 13])
                .size(15)
                .style(input),
            text("Se o PC antigo ainda existir com o Carillon, não abra os dois: seus amigos vão ver duas cópias da mesma conta.")
                .size(12)
                .color(FAINT),
            self.nav("Restaurar", self.backup.is_some() && !self.password.is_empty(), true),
        ]
        .spacing(16)
        .into()
    }
}
