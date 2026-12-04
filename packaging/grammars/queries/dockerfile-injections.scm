; RUN / CMD / ENTRYPOINT shell commands are shell code.
((shell_command
   (shell_fragment) @injection.content)
 (#set! injection.language "bash")
 (#set! injection.combined))
