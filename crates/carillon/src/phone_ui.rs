//! Celular como microfone, alto-falante e câmera: liga o servidor local e mostra o QR.

use std::sync::Arc;

use carillon_phone::PhoneServer;
use iced::{
    Alignment, Element, Length, Task,
    widget::{button, column, container, image, row, space, text, toggler},
};

use crate::{App, Modal, Msg, style::*, ui::*};

#[derive(Debug, Clone)]
pub enum PhMsg {
    Toggle(bool),
    NewCode,
    Kick,
}

#[derive(Default)]
pub struct PhoneUi {
    pub server: Option<Arc<PhoneServer>>,
    pub qr: Option<(String, image::Handle)>,
    pub error: Option<String>,
    last: carillon_phone::Status,
}

impl App {
    pub(crate) fn phone_start(&mut self) {
        let dir = carillon_core::Config::from_env().data_dir.join("celular");
        match PhoneServer::start(&dir, || {}) {
            Ok(s) => {
                self.ph.server = Some(Arc::new(s));
                self.ph.error = None;
                self.phone_refresh_qr();
            }
            Err(e) => {
                tracing::warn!("celular: {e:#}");
                self.ph.error = Some(format!("Não deu para ligar: {e:#}"));
            }
        }
    }

    fn phone_refresh_qr(&mut self) {
        let Some(s) = &self.ph.server else {
            self.ph.qr = None;
            return;
        };
        let Some(url) = s.url() else {
            self.ph.qr = None;
            return;
        };
        if self.ph.qr.as_ref().is_some_and(|(u, _)| *u == url) {
            return;
        }
        if let Some((w, h, px)) = carillon_phone::qr_rgba(&url, 6) {
            self.ph.qr = Some((url, image::Handle::from_rgba(w, h, px)));
        }
    }

    /// Listas de dispositivos do rascunho das configurações (o celular entra/sai).
    fn phone_refresh_lists(&mut self) {
        if let Some(Modal::Settings(d)) = &mut self.modal {
            let dd = crate::DEFAULT_DEV.to_string();
            d.ins = std::iter::once(dd.clone()).chain(carillon_voice::input_devices()).collect();
            d.outs = std::iter::once(dd.clone()).chain(carillon_voice::output_devices()).collect();
            d.cams = std::iter::once(dd).chain(carillon_screen::camera::cameras()).collect();
        }
    }

    pub(crate) fn update_phone(&mut self, m: PhMsg) -> Task<Msg> {
        match m {
            PhMsg::Toggle(on) => {
                if let Some(n) = &self.node {
                    let _ = n.set_flag("phone.enabled", on);
                }
                if on {
                    self.phone_start();
                } else if let Some(s) = self.ph.server.take() {
                    s.stop();
                    self.ph.qr = None;
                }
                self.phone_refresh_lists();
            }
            PhMsg::NewCode => {
                if let Some(s) = &self.ph.server {
                    s.new_code();
                }
                self.ph.qr = None;
                self.phone_refresh_qr();
            }
            PhMsg::Kick => {
                if let Some(s) = &self.ph.server {
                    s.kick();
                }
            }
        }
        Task::none()
    }

    /// Chamado a cada segundo: o IP pode mudar (Wi-Fi trocou).
    pub(crate) fn phone_tick(&mut self) {
        let Some(s) = self.ph.server.clone() else { return };
        self.phone_refresh_qr();
        let st = s.status();
        if st != self.ph.last {
            let n = self.node.clone();
            let chosen = |k: &str| n.as_ref().and_then(|n| n.setting(k)).filter(|s| !s.is_empty());
            let dev = st.device.clone().unwrap_or_else(|| "O celular".into());
            if st.mic && !self.ph.last.mic && chosen("voice.in").as_deref() != Some(carillon_phone::MIC) {
                self.toast(format!("📱 {dev} está oferecendo o microfone. Para usar, escolha \"{}\" em Configurações › Voz e áudio.", carillon_phone::MIC));
            }
            if st.speaker && !self.ph.last.speaker && chosen("voice.out").as_deref() != Some(carillon_phone::SPEAKER) {
                self.toast(format!("📱 {dev} está oferecendo o alto-falante. Para usar, escolha \"{}\" em Configurações › Voz e áudio.", carillon_phone::SPEAKER));
            }
            if st.device.is_some() != self.ph.last.device.is_some() {
                self.phone_refresh_lists();
            }
            self.ph.last = st;
        }
    }

    pub(crate) fn phone_settings(&self) -> Element<'_, Msg> {
        let on = self.ph.server.is_some();
        let mut col = column![
            text("CELULAR").size(11).font(SEMIBOLD).color(FAINT),
            row![
                column![
                    text("Usar o celular como microfone, alto-falante ou câmera").size(15).font(SEMIBOLD),
                    text("Pela rede local (o celular precisa estar no mesmo Wi-Fi). Nada sai da sua casa.").size(12).color(MUTED),
                ]
                .spacing(3)
                .width(Length::Fill),
                toggler(on).on_toggle(|v| Msg::Ph(PhMsg::Toggle(v))).size(22),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        ]
        .spacing(12);
        if let Some(e) = &self.ph.error {
            col = col.push(text(e.clone()).size(12).color(BAD));
        }
        let Some(s) = &self.ph.server else { return col.into() };
        let st = s.status();
        let status: Element<_> = match &st.device {
            Some(d) => {
                let mut what = Vec::new();
                if st.mic {
                    what.push("microfone");
                }
                if st.speaker {
                    what.push("alto-falante");
                }
                if st.camera {
                    what.push("câmera");
                }
                let what = if what.is_empty() { "nada ligado ainda".to_string() } else { what.join(", ") };
                row![
                    container(space()).width(9).height(9).style(panel(GOOD, 5.0)),
                    column![text(format!("{d} conectado")).size(13).font(SEMIBOLD), text(format!("Oferecendo: {what}")).size(12).color(MUTED)].spacing(2),
                    space::horizontal(),
                    button(text("Desconectar").size(12)).padding([6, 10]).style(btn_secondary).on_press(Msg::Ph(PhMsg::Kick)),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into()
            }
            None => row![
                container(space()).width(9).height(9).style(panel(FAINT, 5.0)),
                text("Nenhum celular conectado").size(13).color(MUTED)
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
        };
        let qr: Element<_> = match &self.ph.qr {
            Some((_, h)) => container(image(h.clone()).filter_method(image::FilterMethod::Nearest).width(190).height(190)).padding(4).style(panel(iced::Color::WHITE, 8.0)).into(),
            None => container(text("Sem rede local: conecte o computador a um Wi-Fi ou cabo.").size(12).color(BAD)).width(190).into(),
        };
        let url = self.ph.qr.as_ref().map(|(u, _)| u.split('#').next().unwrap_or(u).to_string()).unwrap_or_default();
        let steps = column![
            text("1. Abra a câmera do celular e aponte para o código.").size(13),
            text("2. Na primeira vez o navegador avisa \"conexão não é particular\": toque em Avançado → Continuar. É o certificado do seu próprio Carillon.").size(13),
            text("3. Ligue microfone, alto-falante ou câmera na página que abrir.").size(13),
            text("4. Aqui, escolha \"Celular (…)\" em Microfone, Saída ou Câmera, logo acima.").size(13),
            text(url).size(12).color(FAINT),
            row![
                button(row![icon(&ICONS.refresh, 13.0, TEXT), text("Gerar novo código").size(12)].spacing(6).align_y(Alignment::Center))
                    .padding([6, 10])
                    .style(btn_secondary)
                    .on_press(Msg::Ph(PhMsg::NewCode)),
                text("o celular antigo perde o acesso").size(11).color(FAINT),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(7)
        .width(Length::Fill);
        col = col.push(status);
        col = col.push(row![qr, steps].spacing(18).align_y(Alignment::Start));
        if cfg!(windows) {
            col = col.push(text("Se o Windows perguntar sobre o firewall, permita o Carillon em redes privadas.").size(12).color(FAINT));
        }
        col.into()
    }
}
