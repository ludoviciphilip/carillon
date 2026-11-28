//! "Iniciar com o sistema": abre o Carillon escondido na bandeja (`--minimized`)
//! quando a pessoa entra no computador.
//! - Linux: `~/.config/autostart/carillon.desktop` (padrão XDG: GNOME, KDE, e o
//!   Hyprland com `exec-once = dex -a` ou similares).
//! - Windows: valor `Carillon` em `HKCU\…\Run` (o mesmo que o instalador grava).

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    fn file() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("autostart").join("carillon.desktop"))
    }

    pub fn enabled() -> bool {
        file().is_some_and(|f| f.exists())
    }

    pub fn set(on: bool) -> std::io::Result<()> {
        let Some(f) = file() else { return Ok(()) };
        if !on {
            return match std::fs::remove_file(&f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let exe = crate::update::exe().unwrap_or_else(|| "carillon".into());
        std::fs::create_dir_all(f.parent().unwrap())?;
        std::fs::write(
            &f,
            format!(
                "[Desktop Entry]\nType=Application\nName=Carillon\nComment=Abre o Carillon na bandeja\nExec=\"{}\" --minimized\nIcon=carillon\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            ),
        )
    }

    pub fn sync_version() {}
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW},
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const UNINST: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Carillon";

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn set_sz(key: &str, name: &str, value: &str) -> bool {
        let v = w(value);
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, w(key).as_ptr(), w(name).as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32)
                == ERROR_SUCCESS
        }
    }

    pub fn enabled() -> bool {
        let mut size = 0u32;
        unsafe {
            RegGetValueW(HKEY_CURRENT_USER, w(RUN).as_ptr(), w("Carillon").as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
                == ERROR_SUCCESS
        }
    }

    pub fn set(on: bool) -> std::io::Result<()> {
        if on {
            let exe = crate::update::exe().ok_or_else(|| std::io::Error::other("sem caminho do executável"))?;
            if !set_sz(RUN, "Carillon", &format!("\"{}\" --minimized", exe.display())) {
                return Err(std::io::Error::other("não consegui gravar no registro"));
            }
        } else if enabled() {
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, w(RUN).as_ptr(), w("Carillon").as_ptr()) };
        }
        Ok(())
    }

    /// Depois de uma atualização automática, "Aplicativos instalados" mostra a versão certa.
    pub fn sync_version() {
        let mut k: HKEY = std::ptr::null_mut();
        let exists = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w(UNINST).as_ptr(), 0, KEY_READ, &mut k) == ERROR_SUCCESS };
        if exists {
            unsafe { RegCloseKey(k) };
            set_sz(UNINST, "DisplayVersion", crate::update::CURRENT);
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub fn enabled() -> bool {
        false
    }
    pub fn set(_: bool) -> std::io::Result<()> {
        Ok(())
    }
    pub fn sync_version() {}
}

pub use imp::{enabled, set, sync_version};
