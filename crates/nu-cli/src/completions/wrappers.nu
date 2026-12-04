# The commands that run another command, written in the completion language: their own
# options, and the command line they run, which completes as a line of its own.

# Run a command as another user.
extern sudo [
    ...env: [name: string@none "=" text]    # Variables to set for the command, NAME=value
    --auth-type(-a): string@none            # PAM authentication type
    --close-from(-C): string@none           # Close file descriptors >= num
    --login-class(-c): string@none          # BSD login class
    --chdir(-D): directory@cwd              # Run the command in this directory
    --group(-g): string@groups              # Run the command as this group
    --host(-h)[=]: string@hosts             # Run the command on this host
    --prompt(-p): string@none               # Custom password prompt
    --chroot(-R): directory                 # Change the root directory
    --role(-r): string@none                 # SELinux role
    --type(-t): string@none                 # SELinux type
    --command-timeout(-T): string@none      # Command timeout
    --other-user(-U): string@users          # List another user's privileges
    --user(-u): string@users                # Run the command as this user
    --preserve-env(-E)                      # Preserve the user's environment
    --set-home(-H)                          # Set HOME to the target user's home
    --login(-i)                             # Run a login shell
    --shell(-s)                             # Run a shell
    --non-interactive(-n)                   # Avoid prompting for a password
    --reset-timestamp(-k)                   # Invalidate cached credentials
    --list(-l)                              # List the user's privileges
    --background(-b)                        # Run the command in the background
    --askpass(-A)                           # Use a helper program for the password
    ...command: string@command              # The command to run
]

# Edit files, manage the cached credentials, or print the version, instead of running a command.
extern sudo [
    (
        --edit(-e)                          # Edit files instead of running a command
        | --remove-timestamp(-K)            # Remove the cached credentials
        | --validate(-v)                    # Update the cached credentials
        | --version(-V)                     # Print the version
    )
    --user(-u): string@users                # Run the command as this user
    --group(-g): string@groups              # Run the command as this group
    --host(-h)[=]: string@hosts             # Run the command on this host
    --prompt(-p): string@none               # Custom password prompt
    --non-interactive(-n)                   # Avoid prompting for a password
    --askpass(-A)                           # Use a helper program for the password
    --close-from(-C): string@none           # Close file descriptors >= num
    --chdir(-D): directory@cwd              # Run the command in this directory
    --role(-r): string@none                 # SELinux role
    --type(-t): string@none                 # SELinux type
    --command-timeout(-T): string@none      # Command timeout
]

# The files `sudo -e` edits.
extern "sudo -e" [
    ...files: path                          # The files to edit
]

# Run a command as another user (OpenBSD).
extern doas [
    -u: string@users                        # Run the command as this user
    -C: path                                # Check a config file
    -L                                      # Clear persisted authorizations
    -n                                      # Non-interactive mode
    -s                                      # Run a shell
    ...command: string@command              # The command to run
]

# Run a command in a modified environment.
extern env [
    ("-")?                                  # Start with an empty environment, as -i does
    ...env: [name: string@none "=" text]    # Variables to set, NAME=value (offered as NAME=)
    --unset(-u): string@env                 # Remove a variable from the environment
    --chdir(-C): directory@cwd              # Change the working directory
    --split-string(-S): string@none         # Process and split a string into arguments
    --argv0(-a): string@none                # Pass this as argv[0]
    --file(-f): path                        # Read the environment from a file
    -P: string@none                         # Alternate PATH
    --ignore-environment(-i)                # Start with an empty environment
    --null(-0)                              # End each output line with NUL
    --debug(-v)                             # Print verbose information
    ...command: string@command              # The command to run
]

# Run a command with a modified scheduling priority.
extern nice [
    --adjustment(-n): int@none              # Add this to the niceness
    -<adjustment>: int@none                 # Add this to the niceness (-10)
    ...command: string@command              # The command to run
]

# Run a command immune to hangups.
extern nohup [
    ...command: string@command              # The command to run
]

# Time a command.
extern time [
    --output(-o): path                      # Write the timing to a file
    --format(-f): string@none               # Output format
    --portability(-p)                       # POSIX output format
    --verbose(-v)                           # Verbose output
    --append(-a)                            # Append to the output file
    -l                                      # Print rusage (BSD)
    -h                                      # Human-readable output (BSD)
    ...command: string@command              # The command to time
]

# Run a command with a time limit.
extern timeout [
    --signal(-s): string@signals            # Signal to send on timeout
    --kill-after(-k): string@none           # Send KILL after this duration
    --foreground                            # Let the command read from the TTY
    --preserve-status                       # Exit with the command's status
    --verbose(-v)                           # Report any signal sent to stderr
    duration: string@none                   # How long the command may run
    ...command: string@command              # The command to run
]

# Run a command periodically, showing its output.
extern watch [
    --interval(-n): string@none             # Seconds to wait between updates
    --equexit(-q): string@none              # Exit when the output is unchanged for N cycles
    --shotsdir(-s): directory               # Screenshot directory
    --differences(-d)[=]: string@none       # Highlight the differences between updates
    --no-title(-t)                          # Turn off the header
    --color(-c)                             # Interpret ANSI color sequences
    --errexit(-e)                           # Freeze updates on a command error
    --chgexit(-g)                           # Exit when the output changes
    --exec(-x)                              # Pass the command to exec instead of sh -c
    ...command: string@command              # The command to run
]

# Build and run command lines from standard input.
extern xargs [
    --arg-file(-a): path                    # Read the items from a file
    --delimiter(-d): string@none            # Input delimiter
    -E: string@none                         # Logical EOF string
    -e[=]: string@none                      # Logical EOF string (deprecated)
    -I: string@none                         # Replace this string in the initial arguments
    -i[=]: string@none                      # Replace string (deprecated)
    -J: string@none                         # Replace string (BSD)
    --max-lines(-L): string@none            # At most this many input lines per command
    -l[=]: string@none                      # At most this many input lines (deprecated)
    --max-args(-n): string@none             # At most this many arguments per command
    --max-procs(-P): string@none            # Run up to this many processes at a time
    -R: string@none                         # At most this many replacements (BSD)
    --max-chars(-s): string@none            # At most this many characters per command
    -S: string@none                         # At most this many characters replaced (BSD)
    --process-slot-var: string@env          # Set this variable to the process slot
    --null(-0)                              # Items are terminated by NUL
    --no-run-if-empty(-r)                   # Do not run the command if the input is empty
    --verbose(-t)                           # Print each command line before running it
    --interactive(-p)                       # Ask before running each command
    ...command: string@command              # The command to run
]

# Replace the shell with a command.
extern exec [
    -a: string@none                         # Pass this as argv[0]
    -c                                      # Run with an empty environment
    -l                                      # Place a dash at the start of argv[0]
    ...command: string@command              # The command to run
]

# Trace the system calls of a command.
extern strace [
    -e: string@none                         # Qualifying expression
    -o: path                                # Write the trace to a file
    -p: int@processes                       # Attach to a process
    -s: string@none                         # Longest string to print
    -f                                      # Trace child processes
    -c                                      # Count time, calls and errors
    -t                                      # Prefix each line with the time
    ...command: string@command              # The command to trace
]

# Run a command under a Valgrind tool.
extern valgrind [
    --tool: string@[memcheck cachegrind callgrind helgrind drd massif dhat]  # The tool to run
    --leak-check: string@[no summary yes full]  # How to search for memory leaks
    --log-file: path                        # Write the log to a file
    --verbose(-v)                           # Be more verbose
    --quiet(-q)                             # Run silently
    ...command: string@command              # The command to run
]
