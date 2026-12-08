    use super::*;

    /// The text of the bytes tinted `t`, as separate runs.
    fn runs(text: &str, t: Tint) -> Vec<String> {
        let mut out = Vec::new();
        classify(text, &mut out);
        spans(text, &out, t)
    }

    /// The same for a typed command from byte `from` on (a first line, see [`classify_command`]).
    fn command_runs(text: &str, from: usize, t: Tint) -> Vec<String> {
        let mut out = Vec::new();
        classify_command(text, from, true, &mut out);
        spans(text, &out, t)
    }

    fn spans(text: &str, out: &[Option<Tint>], t: Tint) -> Vec<String> {
        let mut res = Vec::new();
        let mut cur: Option<(usize, usize)> = None;
        for (i, tint) in out.iter().enumerate() {
            if *tint == Some(t) {
                cur = match cur {
                    Some((a, _)) => Some((a, i + 1)),
                    None => Some((i, i + 1)),
                };
            } else if let Some((a, b)) = cur.take() {
                res.push(text[a..b].to_string());
            }
        }
        if let Some((a, b)) = cur {
            res.push(text[a..b].to_string());
        }
        res
    }

    fn tinted(text: &str) -> bool {
        let mut out = Vec::new();
        classify(text, &mut out);
        out.iter().any(Option::is_some)
    }

    #[test]
    fn errors_warnings_and_successes_at_the_start_of_a_line() {
        assert_eq!(
            runs("error: could not compile `x`", Tint::Error),
            ["error: could not compile `x`"]
        );
        assert_eq!(runs("error[E0308]: mismatched types", Tint::Error).len(), 1);
        assert_eq!(runs("Error: ENOENT: no such file", Tint::Error).len(), 1);
        assert_eq!(runs("fatal: not a git repository", Tint::Error).len(), 1);
        assert_eq!(runs("npm ERR! code ELIFECYCLE", Tint::Error).len(), 1);
        assert_eq!(
            runs("npm WARN deprecated foo@1.0.0", Tint::Warning).len(),
            1
        );
        assert_eq!(
            runs("warning: unused variable: `x`", Tint::Warning).len(),
            1
        );
        assert_eq!(runs(" WARN  deprecated rimraf@3", Tint::Warning).len(), 1);
        assert_eq!(
            runs("[2024-05-01 12:00:00] local.ERROR: boom", Tint::Error).len(),
            1
        );
        assert_eq!(
            runs("2024-05-01T12:00:00Z WARN slow query", Tint::Warning).len(),
            1
        );
        assert_eq!(
            runs("PHP Fatal error:  Uncaught Exception: x", Tint::Error).len(),
            1
        );
        assert_eq!(
            runs("PASS  tests/Unit/FooTest.php", Tint::Success),
            ["PASS"]
        );
        assert_eq!(runs("Done in 2.1s", Tint::Success), ["Done"]);
        assert_eq!(runs("OK (5 tests, 9 assertions)", Tint::Success), ["OK"]);
        assert_eq!(runs("ok  \tgithub.com/x/y\t0.2s", Tint::Success).len(), 0);
        assert_eq!(
            runs("FAIL  src/a.test.ts > adds", Tint::Accent),
            ["src/a.test.ts"]
        );
        assert!(!runs("FAIL  src/a.test.ts > adds", Tint::Error).is_empty());
        assert_eq!(runs("   INFO  Running migrations.", Tint::Accent), ["INFO"]);
    }

    #[test]
    fn prose_and_ordinary_words_stay_untouched() {
        for line in [
            "hello world",
            "error handling is hard",
            "the build was ok",
            "Compiling is fun",
            "this is a warning about nothing",
            "PS C:\\Users\\me\\proj>",
            "    return value;",
            "version 1.2.3 released",
            "a/b",
            "and/or",
            "TCP/IP",
            "e.g. this",
            "- item one",
            "",
            "   ",
        ] {
            let mut out = Vec::new();
            classify(line, &mut out);
            // `Compiling ` is muted on purpose (cargo); everything else is untouched.
            if !line.starts_with("Compiling") {
                assert!(!tinted(line), "{line:?} was tinted: {out:?}");
            }
        }
    }

    #[test]
    fn symbols_of_test_runners() {
        assert_eq!(runs(" ✓ src/a.test.ts (3 tests) 5ms", Tint::Success), ["✓"]);
        assert_eq!(runs(" ✗ it fails", Tint::Error), ["✗"]);
        assert_eq!(runs(" × it fails 2ms", Tint::Error), ["×"]);
        assert_eq!(runs("  ⚠ careful", Tint::Warning), ["⚠"]);
    }

    #[test]
    fn paths_with_positions_and_urls() {
        assert_eq!(
            runs("  --> src/main.rs:4:5", Tint::Accent),
            ["src/main.rs:4:5"]
        );
        assert_eq!(
            runs("src/app.ts(12,5): error TS2322: bad", Tint::Accent),
            ["src/app.ts(12,5)"]
        );
        assert_eq!(
            runs("src/app.ts(12,5): error TS2322: bad", Tint::Error),
            ["error TS2322:"]
        );
        assert_eq!(
            runs("in C:\\www\\app\\Foo.php on line 12", Tint::Accent),
            ["C:\\www\\app\\Foo.php"]
        );
        assert_eq!(runs("see (./run.sh) now", Tint::Accent), ["./run.sh"]);
        assert_eq!(
            runs("Local: http://localhost:5173/", Tint::Accent),
            ["http://localhost:5173/"]
        );
        assert_eq!(runs("open composer.json", Tint::Accent), ["composer.json"]);
        assert_eq!(
            runs("at /var/www/app/Http/Kernel.php:30", Tint::Accent),
            ["/var/www/app/Http/Kernel.php:30"]
        );
        assert!(runs("took 3.14 seconds", Tint::Accent).is_empty());
        assert!(runs("version v1.2.3", Tint::Accent).is_empty());
        assert!(runs("console.error(x)", Tint::Accent).is_empty());
    }

    #[test]
    fn durations_and_sizes() {
        assert_eq!(runs("done in 120ms", Tint::Muted), ["120ms"]);
        assert_eq!(runs("took 1m23s total", Tint::Muted), ["1m23s"]);
        assert_eq!(runs("(12.5s)", Tint::Muted), ["12.5s"]);
        assert_eq!(runs("dist/app.js  120.4 kB", Tint::Muted), ["120.4 kB"]);
        assert_eq!(runs("Memory: 10.00 MB", Tint::Muted), ["10.00 MB"]);
        assert_eq!(runs("size 3.2MB", Tint::Muted), ["3.2MB"]);
        assert_eq!(
            runs("Time: 00:00.123, Memory: 8.00 MB", Tint::Muted).len(),
            1
        );
    }

    #[test]
    fn git_status_and_diff() {
        assert_eq!(runs("\tmodified:   src/a.rs", Tint::Warning), ["modified:"]);
        assert_eq!(runs("\tnew file:   b.txt", Tint::Success), ["new file:"]);
        assert_eq!(runs("\tdeleted:    c.txt", Tint::Error), ["deleted:"]);
        assert_eq!(
            runs("Changes not staged for commit:", Tint::Warning).len(),
            1
        );
        assert_eq!(runs(" M src/main.rs", Tint::Warning), ["M"]);
        assert_eq!(runs("?? notes.md", Tint::Error), ["??"]);
        assert_eq!(runs("A  new/file.rs", Tint::Success), ["A"]);
        assert_eq!(
            runs("@@ -1,4 +1,5 @@ fn main()", Tint::Accent),
            ["@@ -1,4 +1,5 @@"]
        );
        assert_eq!(runs("+let x = 1;", Tint::Success), ["+let x = 1;"]);
        assert_eq!(runs("-let y = 2;", Tint::Error), ["-let y = 2;"]);
        assert_eq!(runs("+++ b/src/a.rs", Tint::Muted).len(), 1);
        assert_eq!(runs("diff --git a/a b/a", Tint::Muted).len(), 1);
        assert!(
            !tinted("-rw-r--r-- 1 me me 10 a.txt")
                || runs("-rw-r--r-- 1 me me 10 a.txt", Tint::Error).is_empty()
        );
        assert!(runs("- name: build", Tint::Error).is_empty());
        assert_eq!(runs("<<<<<<< HEAD", Tint::Error).len(), 1);
    }

    #[test]
    fn http_status_codes_in_request_logs() {
        assert_eq!(runs("GET /api/users 200 12ms", Tint::Success), ["200"]);
        assert_eq!(runs("POST /login 422", Tint::Warning), ["422"]);
        assert_eq!(
            runs("127.0.0.1 - \"GET /x HTTP/1.1\" 500 123", Tint::Error),
            ["500"]
        );
        assert_eq!(runs("GET /old 301", Tint::Accent), ["301"]);
        assert!(runs("took 200 items", Tint::Success).is_empty());
        assert!(runs("port 404 is open", Tint::Warning).is_empty());
        assert_eq!(runs("status: 503", Tint::Error), ["503"]);
    }

    #[test]
    fn stack_frames() {
        assert!(!runs("    at Object.<anonymous> (/app/x.js:10:5)", Tint::Muted).is_empty());
        assert_eq!(
            runs("    at Object.<anonymous> (/app/x.js:10:5)", Tint::Accent),
            ["/app/x.js:10:5"]
        );
        assert!(!runs("#0 /var/www/a.php(12): Foo->bar()", Tint::Muted).is_empty());
        assert_eq!(
            runs("#0 /var/www/a.php(12): Foo->bar()", Tint::Accent),
            ["/var/www/a.php(12)"]
        );
        assert!(!runs("  File \"app.py\", line 3, in run", Tint::Muted).is_empty());
        assert_eq!(
            runs("Traceback (most recent call last):", Tint::Error).len(),
            1
        );
        assert_eq!(runs("ValueError: bad value", Tint::Error).len(), 1);
        assert!(!runs("thread 'main' panicked at src/main.rs:2:5:", Tint::Error).is_empty());
        assert!(!runs("   0: std::rt::lang_start", Tint::Muted).is_empty());
    }

    #[test]
    fn tool_conventions() {
        // cargo test
        assert_eq!(runs("test tint::basic ... ok", Tint::Success), ["ok"]);
        assert_eq!(runs("test tint::basic ... FAILED", Tint::Error), ["FAILED"]);
        let line = "test result: ok. 3 passed; 0 failed; 0 ignored";
        assert_eq!(runs(line, Tint::Success), ["3 passed"].map(String::from));
        assert!(!runs(line, Tint::Muted).is_empty());
        assert_eq!(
            runs("test result: FAILED. 1 passed; 2 failed;", Tint::Error),
            ["FAILED", "2 failed"]
        );
        // vitest summary
        assert_eq!(
            runs(" Test Files  1 failed | 2 passed (3)", Tint::Error),
            ["1 failed"]
        );
        // phpunit
        assert_eq!(
            runs("Tests: 5, Assertions: 7, Failures: 1.", Tint::Error),
            ["Failures: 1"]
        );
        assert_eq!(runs("FAILURES!", Tint::Error).len(), 1);
        // composer
        assert_eq!(
            runs(
                "  - Installing laravel/framework (v11.0.0): Extracting archive",
                Tint::Success
            ),
            ["Installing"]
        );
        assert_eq!(
            runs("  - Removing foo/bar (1.0)", Tint::Error),
            ["Removing"]
        );
        assert!(!runs("Generating optimized autoload files", Tint::Muted).is_empty());
        // artisan
        assert_eq!(
            runs(
                "  2024_01_01_000000_create_users_table ........ 12ms DONE",
                Tint::Success
            ),
            ["DONE"]
        );
        assert_eq!(
            runs(
                "  2024_01_01_000000_create_users_table ........ 12ms DONE",
                Tint::Muted
            )
            .len(),
            2
        );
        // tsc
        assert_eq!(runs("Found 2 errors in 1 file.", Tint::Error), ["2 errors"]);
        assert_eq!(runs("Found 0 errors.", Tint::Success), ["0 errors"]);
        // pnpm
        assert_eq!(
            runs(" ERR_PNPM_NO_PKG_MANIFEST  No package.json", Tint::Error),
            ["ERR_PNPM_NO_PKG_MANIFEST"]
        );
    }

    #[test]
    fn multibyte_text_never_panics_and_keeps_alignment() {
        for line in [
            "日本語のエラー: ファイル",
            "ñandú error: ✓ ok",
            "✓✓✓ 12ms",
            "héllo/wörld.rs:3",
            "— ✗ —",
        ] {
            let mut out = Vec::new();
            classify(line, &mut out);
            assert_eq!(out.len(), line.len());
        }
    }

    #[test]
    fn typed_command_words_get_their_own_tints() {
        let line = "aws ssm start-session --target i-0042f --parameters '{\"host\":[\"x\"]}'";
        assert_eq!(command_runs(line, 0, Tint::Command), ["aws"]);
        assert_eq!(
            command_runs(line, 0, Tint::Subcommand),
            ["ssm", "start-session"]
        );
        assert_eq!(
            command_runs(line, 0, Tint::Flag),
            ["--target", "--parameters"]
        );
        assert_eq!(
            command_runs(line, 0, Tint::String),
            ["'{\"host\":[\"x\"]}'"]
        );
        // The id and the numbers keep the text colour.
        let mut out = Vec::new();
        classify_command(line, 0, true, &mut out);
        assert!(out[line.find("i-0042f").unwrap()].is_none());
    }

    #[test]
    fn only_the_command_after_the_prompt_is_read() {
        let row = "PS C:\\work> git commit -m \"fix bug\"";
        let from = row.find("git").unwrap();
        assert_eq!(command_runs(row, from, Tint::Command), ["git"]);
        assert_eq!(command_runs(row, from, Tint::Subcommand), ["commit"]);
        assert_eq!(command_runs(row, from, Tint::Flag), ["-m"]);
        assert_eq!(command_runs(row, from, Tint::String), ["\"fix bug\""]);
        let mut out = Vec::new();
        classify_command(row, from, true, &mut out);
        assert!(out[..from].iter().all(Option::is_none), "prompt untouched");
    }

    #[test]
    fn pipelines_redirections_and_assignments() {
        let line = "cargo build 2>&1 | grep -v warning";
        assert_eq!(command_runs(line, 0, Tint::Command), ["cargo", "grep"]);
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["build"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["-v"]);
        assert!(command_runs(line, 0, Tint::Accent).is_empty());

        // An assignment is not the program; `.exe` and an unclosed quote are handled too.
        let line = "NODE_ENV=prod git.exe log --format='%h";
        assert_eq!(command_runs(line, 0, Tint::Command), ["git.exe"]);
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["log"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["--format"]);
        assert_eq!(command_runs(line, 0, Tint::String), ["'%h"]);

        let line = "> out.txt";
        assert!(command_runs(line, 0, Tint::Command).is_empty());
    }

    #[test]
    fn subcommands_stop_at_the_first_flag_and_unknown_tools_have_none() {
        let line = "kubectl get pods -n prod";
        assert_eq!(command_runs(line, 0, Tint::Subcommand), ["get", "pods"]);
        assert_eq!(command_runs(line, 0, Tint::Flag), ["-n"]);

        let line = "mytool build --fast 42";
        assert_eq!(command_runs(line, 0, Tint::Command), ["mytool"]);
        assert!(command_runs(line, 0, Tint::Subcommand).is_empty());
        assert_eq!(command_runs(line, 0, Tint::Flag), ["--fast"]);

        // `docker compose up`: three words of subcommands.
        assert_eq!(
            command_runs("docker compose up -d", 0, Tint::Subcommand),
            ["compose", "up"]
        );
    }

    #[test]
    fn continuation_lines_have_no_program() {
        let line = "start-session --target x";
        let mut out = Vec::new();
        classify_command(line, 0, false, &mut out);
        assert_eq!(spans(line, &out, Tint::Flag), ["--target"]);
        assert!(spans(line, &out, Tint::Command).is_empty(), "no program");
        assert!(
            spans(line, &out, Tint::Subcommand).is_empty(),
            "no subcommand"
        );
    }

    #[test]
    fn npm_echo_lines_name_the_script() {
        assert_eq!(runs("> astro dev", Tint::Command), ["astro"]);
        assert_eq!(runs("> astro dev", Tint::Subcommand), ["dev"]);
        assert_eq!(runs("> app@1.0.0 start", Tint::Subcommand), ["start"]);
        // Not an echo: a number after the `>`.
        assert!(!tinted("> 1 + 2 = 3"));
    }

    #[test]
    fn output_rows_do_not_get_command_tints() {
        assert!(!tinted("aws ssm start-session --target x"));
        assert!(!tinted("git commit -m fix"));
    }

    #[test]
    fn multibyte_commands_and_out_of_range_starts_are_safe() {
        assert_eq!(command_runs("echo ñandú --x=é 'ü'", 0, Tint::Flag), ["--x"]);
        let mut out = Vec::new();
        classify_command("git", 10, true, &mut out);
        assert!(out.iter().all(Option::is_none));
        classify_command("", 0, true, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn classifying_a_large_buffer_is_fast() {
        let samples = [
            "error[E0308]: mismatched types",
            "  --> src/main.rs:4:5",
            "test result: ok. 3 passed; 0 failed; 0 ignored",
            "GET /api/users 200 12ms",
            "plain output without anything special in it at all",
            "    at Object.<anonymous> (/app/x.js:10:5)",
            "   INFO  Running migrations.",
            "\tmodified:   src/app.rs",
            "dist/assets/index-abc123.js   120.40 kB",
        ];
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        let n = 100_000;
        for i in 0..n {
            classify(samples[i % samples.len()], &mut out);
        }
        let per_line = start.elapsed() / n as u32;
        // Generous bound for debug builds on a busy CI box: the point is "microseconds", not ms.
        assert!(
            per_line < std::time::Duration::from_micros(200),
            "{per_line:?} per line"
        );
    }
