// ------------ Launcher Executable ------------
// The launcher's program entry, which limits where libraries load from and hands to the library's run.
// Release builds use the Windows subsystem, so no console window opens.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Starts the launcher by running the library's boot sequence.
fn main() {
    peebify_helpers::common::limit_dll_search();
    peebify_launcher_lib::run();
}
