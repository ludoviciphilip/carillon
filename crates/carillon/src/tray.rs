//! Ícone na bandeja do sistema e "só uma instância aberta".
//!
//! - Linux: StatusNotifierItem (ksni, D-Bus puro), funciona em KDE, GNOME com extensão,
//!   Waybar, Quickshell/Caelestia...
//! - Windows: tray-icon (Win32) numa thread com laço de mensagens próprio.
//! - Segunda instância: encontra a primeira (trava em `instance.lock` + porta local em
//!   `instance.port`), pede para ela aparecer e sai. Duas cópias abertas com a mesma
//!   conta pareceriam um clone para os amigos.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use iced::{Subscription, futures::stream};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
}

struct Chan {
    tx: mpsc::UnboundedSender<TrayEvent>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<TrayEvent>>>,
}

fn chan() -> &'static Chan {
    static C: OnceLock<Chan> = OnceLock::new();
    C.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        Chan { tx, rx: Mutex::new(Some(rx)) }
    })
}

fn send(e: TrayEvent) {
    let _ = chan().tx.send(e);
}

/// Eventos da bandeja e de outras instâncias.
pub fn subscription() -> Subscription<TrayEvent> {
    Subscription::run(|| {
        let rx = chan().rx.lock().unwrap().take();
        stream::unfold(rx, |rx| async move {
            let mut rx = rx?;
            let e = rx.recv().await?;
            Some((e, Some(rx)))
        })
    })
}

/// Ícone 32x32 RGBA.
fn icon_rgba(size: u32) -> (u32, u32, Vec<u8>) {
    match image::load_from_memory(include_bytes!("../assets/icon-256.png")) {
        Ok(img) => {
            let img = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgba8();
            (size, size, img.into_raw())
        }
        Err(_) => (1, 1, vec![0, 0, 0, 0]),
    }
}

// ---------------------------------------------------------------- bandeja

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    struct Tray {
        icon: Vec<ksni::Icon>,
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "carillon".into()
        }
        fn title(&self) -> String {
            "Carillon".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon.clone()
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            send(TrayEvent::Open);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::*;
            vec![
                StandardItem { label: "Abrir o Carillon".into(), activate: Box::new(|_: &mut Self| send(TrayEvent::Open)), ..Default::default() }
                    .into(),
                MenuItem::Separator,
                StandardItem { label: "Sair".into(), activate: Box::new(|_: &mut Self| send(TrayEvent::Quit)), ..Default::default() }.into(),
            ]
        }
    }

    pub fn start() -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("carillon-bandeja".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                    let _ = tx.send(false);
                    return;
                };
                rt.block_on(async move {
                    use ksni::TrayMethods;
                    let mut icons = Vec::new();
                    for s in [22, 32, 48, 64] {
                        let (w, h, rgba) = icon_rgba(s);
                        // ARGB32 em ordem de rede
                        let data = rgba.chunks(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
                        icons.push(ksni::Icon { width: w as i32, height: h as i32, data });
                    }
                    match (Tray { icon: icons }).spawn().await {
                        Ok(handle) => {
                            let _ = tx.send(true);
                            std::future::pending::<()>().await;
                            drop(handle);
                        }
                        Err(e) => {
                            tracing::info!("sem bandeja do sistema: {e}");
                            let _ = tx.send(false);
                        }
                    }
                });
            })
            .ok();
        rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };

    pub fn start() -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("carillon-bandeja".into())
            .spawn(move || {
                let (w, h, rgba) = icon_rgba(32);
                let open = MenuItem::new("Abrir o Carillon", true, None);
                let quit = MenuItem::new("Sair", true, None);
                let menu = Menu::new();
                let _ = menu.append(&open);
                let _ = menu.append(&PredefinedMenuItem::separator());
                let _ = menu.append(&quit);
                let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
                let tray = Icon::from_rgba(rgba, w, h).ok().and_then(|icon| {
                    TrayIconBuilder::new()
                        .with_icon(icon)
                        .with_tooltip("Carillon")
                        .with_menu(Box::new(menu))
                        .with_menu_on_left_click(false)
                        .build()
                        .ok()
                });
                let _ = tx.send(tray.is_some());
                if tray.is_none() {
                    return;
                }
                MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
                    if e.id == open_id {
                        send(TrayEvent::Open);
                    } else if e.id == quit_id {
                        send(TrayEvent::Quit);
                    }
                })));
                TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        send(TrayEvent::Open);
                    }
                }));
                // o ícone precisa de um laço de mensagens nesta thread
                unsafe {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, TranslateMessage};
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                drop(tray);
            })
            .ok();
        rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub fn start() -> bool {
        false
    }
}

/// Põe o ícone na bandeja. `false` = o sistema não tem bandeja.
pub fn start() -> bool {
    if std::env::var_os("CARILLON_NO_TRAY").is_some() {
        return false;
    }
    imp::start()
}

// ---------------------------------------------------------------- uma instância só

/// Guarda a trava enquanto o app roda.
pub struct Instance {
    _lock: std::fs::File,
}

/// `Ok(Some)` = somos a primeira instância; `Ok(None)` = já havia uma aberta (ela foi
/// chamada para aparecer e esta deve sair).
/// `wait`: quanto esperar a outra cópia soltar a trava (reinício depois de atualizar).
pub fn single_instance(data_dir: &Path, wait: Duration) -> std::io::Result<Option<Instance>> {
    std::fs::create_dir_all(data_dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(data_dir.join("instance.lock"))?;
    let port_file = data_dir.join("instance.port");
    let until = std::time::Instant::now() + wait;
    let mut r = lock.try_lock();
    while matches!(r, Err(std::fs::TryLockError::WouldBlock)) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
        r = lock.try_lock();
    }
    match r {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            if let Ok(p) = std::fs::read_to_string(&port_file)
                && let Ok(port) = p.trim().parse::<u16>()
                && let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))
            {
                let _ = s.write_all(b"carillon:show\n");
            }
            return Ok(None);
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    if let Ok(l) = TcpListener::bind(("127.0.0.1", 0)) {
        let _ = std::fs::write(&port_file, l.local_addr().map(|a| a.port().to_string()).unwrap_or_default());
        std::thread::Builder::new()
            .name("carillon-instancia".into())
            .spawn(move || {
                for mut s in l.incoming().flatten() {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut b = [0u8; 32];
                    if let Ok(n) = s.read(&mut b)
                        && b[..n].starts_with(b"carillon:show")
                    {
                        send(TrayEvent::Open);
                    }
                }
            })
            .ok();
    }
    Ok(Some(Instance { _lock: lock }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segunda_instancia_chama_a_primeira() {
        let d = tempfile::tempdir().unwrap();
        let first = single_instance(d.path(), Duration::ZERO).unwrap();
        assert!(first.is_some());
        let mut rx = chan().rx.lock().unwrap().take().unwrap();
        assert!(single_instance(d.path(), Duration::ZERO).unwrap().is_none(), "a segunda não abre");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let got = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), rx.recv()).await });
        assert_eq!(got.ok().flatten(), Some(TrayEvent::Open), "a primeira foi chamada");
        // reinício: a nova espera a antiga soltar a trava
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(first);
        });
        let d2 = d.path().to_path_buf();
        assert!(single_instance(&d2, Duration::from_secs(5)).unwrap().is_some(), "esperou a primeira fechar");
        t.join().unwrap();
    }
}
