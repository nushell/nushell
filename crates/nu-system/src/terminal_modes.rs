#[cfg(unix)]
use {
    crate::stdin_fd,
    nix::sys::termios::{
        InputFlags, LocalFlags, OutputFlags, SetArg, Termios, tcgetattr, tcsetattr,
    },
};

/// The modes of the terminal before a command runs, to undo changes the prompt can't work with.
///
/// A program that crashes, or that forgets to clean up, can leave the terminal without line breaks
/// or echo, for example. On other systems than Unix, or if stdin isn't a terminal, this does
/// nothing.
pub struct TerminalModes {
    #[cfg(unix)]
    before: Option<Termios>,
}

impl TerminalModes {
    pub fn save() -> Self {
        Self {
            #[cfg(unix)]
            // SAFETY: the file descriptor is only used for this call.
            before: tcgetattr(unsafe { stdin_fd() }).ok(),
        }
    }

    /// Restore how input and output are processed. Other settings, such as the keys or flow
    /// control (`stty -ixon`), stay as the command left them, since they can be changed on purpose.
    pub fn restore(self) {
        #[cfg(unix)]
        {
            const INPUT: InputFlags = InputFlags::ICRNL
                .union(InputFlags::INLCR)
                .union(InputFlags::IGNCR);
            const OUTPUT: OutputFlags = OutputFlags::OPOST.union(OutputFlags::ONLCR);
            const LOCAL: LocalFlags = LocalFlags::ECHO
                .union(LocalFlags::ECHONL)
                .union(LocalFlags::ICANON)
                .union(LocalFlags::IEXTEN)
                .union(LocalFlags::ISIG);

            // SAFETY: the file descriptor is only used for these calls.
            let stdin = unsafe { stdin_fd() };
            let (Some(before), Ok(now)) = (self.before, tcgetattr(&stdin)) else {
                return;
            };
            let mut modes = now.clone();
            modes.input_flags = (now.input_flags - INPUT) | (before.input_flags & INPUT);
            modes.output_flags = (now.output_flags - OUTPUT) | (before.output_flags & OUTPUT);
            modes.local_flags = (now.local_flags - LOCAL) | (before.local_flags & LOCAL);
            if modes != now {
                // Wait for the output that was written with the old modes.
                let _ = tcsetattr(&stdin, SetArg::TCSADRAIN, &modes);
            }
        }
    }
}
