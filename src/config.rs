//! Persistencia ligera de preferencias del HUD en el Registro de Windows (`HKCU`).

use windows::core::w;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_SZ, REG_OPTION_NON_VOLATILE,
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};

const REG_SUBKEY: windows::core::PCWSTR = w!("Software\\AntigravityContextHud");

/// Submodo de seguimiento automático cuando `auto_follow == true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutoFollowMode {
    /// Sigue la ventana/chat abierto por el usuario (`annotations` + título de ventana activa).
    #[default]
    ActiveWindow,
    /// Sigue cualquier agente o proyecto que esté ejecutando herramientas o escribiendo transcripts.
    Activity,
}

impl AutoFollowMode {
    pub fn from_reg_dword(v: u32) -> Self {
        match v {
            1 => Self::Activity,
            _ => Self::ActiveWindow,
        }
    }

    pub fn to_reg_dword(self) -> u32 {
        match self {
            Self::ActiveWindow => 0,
            Self::Activity => 1,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveWindow => "window",
            Self::Activity => "activity",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::ActiveWindow => "AV",
            Self::Activity => "AP",
        }
    }

    pub fn sub_label(self) -> &'static str {
        match self {
            Self::ActiveWindow => "AUTO-V",
            Self::Activity => "AUTO-P",
        }
    }
}

/// Preferencias del usuario para el comportamiento del HUD flotante.
#[derive(Debug, Clone)]
pub struct HudConfig {
    /// Si es `true`, sigue automáticamente el chat activo según `auto_mode`.
    pub auto_follow: bool,
    /// Criterio de seguimiento automático: ventana/chat activo o procesamiento de agentes.
    pub auto_mode: AutoFollowMode,
    /// ID fijado manualmente cuando `auto_follow == false`.
    pub pinned_conv: Option<String>,
    /// Coordenada X personalizada (si el usuario arrastró la barra). `None` = anclaje arriba-derecha.
    pub custom_x: Option<i32>,
    /// Coordenada Y personalizada (si el usuario arrastró la barra). `None` = anclaje arriba-derecha.
    pub custom_y: Option<i32>,
    /// Emitir alerta (globo + sonido sutil) al cruzar el límite real del modelo.
    pub alert_180k: bool,
    /// Interrumpir automáticamente al llegar al límite real (180K), enviar `/compact` y reanudar.
    pub auto_compact_180k: bool,
    /// Mantener siempre visible encima de otras ventanas.
    pub always_on_top: bool,
    /// Sensar y mostrar el HUD solo cuando Antigravity esté en primer plano en Windows.
    pub only_when_foreground: bool,
}

impl Default for HudConfig {
    fn default() -> Self {
        Self {
            auto_follow: true,
            auto_mode: AutoFollowMode::ActiveWindow,
            pinned_conv: None,
            custom_x: None,
            custom_y: None,
            alert_180k: true,
            auto_compact_180k: false,
            always_on_top: true,
            only_when_foreground: false,
        }
    }
}

impl HudConfig {
    /// Carga la configuración guardada desde HKCU o retorna valores por defecto.
    pub fn load() -> Self {
        let mut cfg = Self::default();
        // SAFETY: Lectura estándar de registro bajo HKCU con buffers locales inicializados.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, REG_SUBKEY, 0, KEY_READ, &mut hkey).is_err() {
                return cfg;
            }
            if let Some(v) = read_dword(hkey, w!("AutoFollow")) {
                cfg.auto_follow = v != 0;
            }
            if let Some(v) = read_dword(hkey, w!("AutoMode")) {
                cfg.auto_mode = AutoFollowMode::from_reg_dword(v);
            }
            if let Some(v) = read_dword(hkey, w!("Alert180K")) {
                cfg.alert_180k = v != 0;
            }
            if let Some(v) = read_dword(hkey, w!("AutoCompact180K")) {
                cfg.auto_compact_180k = v != 0;
            }
            if let Some(v) = read_dword(hkey, w!("AlwaysOnTop")) {
                cfg.always_on_top = v != 0;
            }
            if let Some(v) = read_dword(hkey, w!("OnlyWhenForeground")) {
                cfg.only_when_foreground = v != 0;
            }
            if let Some(v) = read_dword(hkey, w!("HasCustomPos"))
                && v != 0
                && let (Some(x), Some(y)) = (read_dword(hkey, w!("PosX")), read_dword(hkey, w!("PosY")))
            {
                cfg.custom_x = Some(x as i32);
                cfg.custom_y = Some(y as i32);
            }
            if let Some(s) = read_string(hkey, w!("PinnedConv"))
                && !s.is_empty()
            {
                cfg.pinned_conv = Some(s);
            }
            let _ = RegCloseKey(hkey);
        }
        cfg
    }

    /// Persiste la configuración actual en HKCU.
    pub fn save(&self) {
        // SAFETY: Escritura estándar de valores DWORD/SZ bajo HKCU.
        unsafe {
            let mut hkey = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                REG_SUBKEY,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .is_err()
            {
                return;
            }
            write_dword(hkey, w!("AutoFollow"), u32::from(self.auto_follow));
            write_dword(hkey, w!("AutoMode"), self.auto_mode.to_reg_dword());
            write_dword(hkey, w!("Alert180K"), u32::from(self.alert_180k));
            write_dword(
                hkey,
                w!("AutoCompact180K"),
                u32::from(self.auto_compact_180k),
            );
            write_dword(hkey, w!("AlwaysOnTop"), u32::from(self.always_on_top));
            write_dword(
                hkey,
                w!("OnlyWhenForeground"),
                u32::from(self.only_when_foreground),
            );
            if let (Some(x), Some(y)) = (self.custom_x, self.custom_y) {
                write_dword(hkey, w!("HasCustomPos"), 1);
                write_dword(hkey, w!("PosX"), x as u32);
                write_dword(hkey, w!("PosY"), y as u32);
            } else {
                write_dword(hkey, w!("HasCustomPos"), 0);
            }
            let pinned = self.pinned_conv.as_deref().unwrap_or("");
            write_string(hkey, w!("PinnedConv"), pinned);
            let _ = RegCloseKey(hkey);
        }
    }
}

unsafe fn read_dword(hkey: HKEY, name: windows::core::PCWSTR) -> Option<u32> {
    let mut val: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            None,
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok()
    };
    ok.then_some(val)
}

unsafe fn write_dword(hkey: HKEY, name: windows::core::PCWSTR, val: u32) {
    let bytes = val.to_le_bytes();
    unsafe {
        let _ = RegSetValueExW(hkey, name, 0, REG_DWORD, Some(&bytes));
    }
}

unsafe fn read_string(hkey: HKEY, name: windows::core::PCWSTR) -> Option<String> {
    let mut size: u32 = 0;
    if unsafe { RegQueryValueExW(hkey, name, None, None, None, Some(&mut size)) }.is_err()
        || size < 2
    {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    if unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
    }
    .is_err()
    {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

unsafe fn write_string(hkey: HKEY, name: windows::core::PCWSTR, val: &str) {
    let wide: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_slice =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(hkey, name, 0, REG_SZ, Some(byte_slice));
    }
}

#[cfg(test)]
mod tests {
    use super::{AutoFollowMode, HudConfig};

    #[test]
    fn default_senses_continuously_with_window_auto_mode() {
        let cfg = HudConfig::default();
        assert!(!cfg.only_when_foreground);
        assert!(cfg.auto_follow);
        assert_eq!(cfg.auto_mode, AutoFollowMode::ActiveWindow);
        assert!(cfg.always_on_top);
        assert!(cfg.alert_180k);
        assert!(!cfg.auto_compact_180k);
    }

    #[test]
    fn auto_mode_dword_and_labels_roundtrip() {
        assert_eq!(AutoFollowMode::from_reg_dword(0), AutoFollowMode::ActiveWindow);
        assert_eq!(AutoFollowMode::from_reg_dword(1), AutoFollowMode::Activity);
        assert_eq!(AutoFollowMode::from_reg_dword(99), AutoFollowMode::ActiveWindow);
        assert_eq!(AutoFollowMode::ActiveWindow.to_reg_dword(), 0);
        assert_eq!(AutoFollowMode::Activity.to_reg_dword(), 1);
        assert_eq!(AutoFollowMode::ActiveWindow.badge(), "AV");
        assert_eq!(AutoFollowMode::Activity.badge(), "AP");
    }
}
