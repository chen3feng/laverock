//! Helpers for the external programs the engines run.

use std::process::Command;

/// Windows `CREATE_NO_WINDOW`: start a console program without a console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keep a spawned console program from opening a console window.
///
/// The desktop shell and the release server are GUI-subsystem processes, so
/// a console child (`audiocpp_server.exe`, a Python runner, ffmpeg, ...)
/// would otherwise flash a window on the desktop for every call. Every call
/// site pipes or discards the child's output, so the window carries nothing
/// the user needs. A no-op away from Windows, where this is not a concept.
pub fn hide_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
