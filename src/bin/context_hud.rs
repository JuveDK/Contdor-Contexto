//! Binario principal del HUD flotante en vivo para Antigravity (`context_hud.exe`).

#![windows_subsystem = "windows"]

fn main() {
    antigravity_context_hud::ui::run_hud_app();
}
