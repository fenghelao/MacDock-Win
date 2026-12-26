// 发布版与桌面预览版不弹出控制台窗口；请勿删除。
#![cfg_attr(
    any(not(debug_assertions), feature = "desktop-preview"),
    windows_subsystem = "windows"
)]

fn main() {
    listrun_lib::run();
}
