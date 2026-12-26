/// Undo changes to the terminal that the prompt can't work with.
///
/// A program that crashes, or that forgets to clean up, can leave the terminal without line breaks
/// or echo, for example. This sets how input and output are processed to what `stty sane` gives.
/// Other settings, such as the keys or flow control (`stty -ixon`), stay as they are, since they
/// can be changed on purpose.
///
/// On other systems than Unix, or if stdin isn't a terminal, this does nothing.
pub fn restore_terminal_modes() {
    #[cfg(unix)]
    {
        use nix::sys::termios::{
            InputFlags, LocalFlags, OutputFlags, SetArg, tcgetattr, tcsetattr,
        };

        // SAFETY: the file descriptor is only used for these calls.
        let stdin = unsafe { crate::stdin_fd() };
        let Ok(now) = tcgetattr(&stdin) else {
            return;
        };
        let mut modes = now.clone();
        modes
            .input_flags
            .remove(InputFlags::INLCR | InputFlags::IGNCR);
        modes.input_flags.insert(InputFlags::ICRNL);
        modes
            .output_flags
            .insert(OutputFlags::OPOST | OutputFlags::ONLCR);
        modes.local_flags.remove(LocalFlags::ECHONL);
        modes
            .local_flags
            .insert(LocalFlags::ECHO | LocalFlags::ICANON | LocalFlags::IEXTEN | LocalFlags::ISIG);
        if modes != now {
            // Don't wait for pending output. If nobody reads it, that would block the prompt.
            let _ = tcsetattr(&stdin, SetArg::TCSANOW, &modes);
        }
    }
}
