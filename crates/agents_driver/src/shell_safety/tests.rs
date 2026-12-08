    use super::*;

    fn scope() -> ReadScope {
        ReadScope {
            cwd: PathBuf::from(r"C:\proj"),
            roots: Vec::new(),
            cargo_src: Some(PathBuf::from(r"C:\Users\u\.cargo\registry\src")),
        }
    }

    fn ok(cmd: &str) {
        if let Err(d) = read_only_verdict(cmd, &scope()) {
            panic!("should be read-only: {cmd:?} -> {}", d.reason);
        }
    }

    fn no(cmd: &str) {
        if read_only_verdict(cmd, &scope()).is_ok() {
            panic!("should be refused: {cmd:?}");
        }
    }

    fn no_cred(cmd: &str) {
        match read_only_verdict(cmd, &scope()) {
            Ok(()) => panic!("should be refused: {cmd:?}"),
            Err(d) => assert!(d.credential, "{cmd:?} -> {}", d.reason),
        }
    }

    #[test]
    fn inspection_commands_are_read_only() {
        for c in [
            "Get-ChildItem",
            "GET-CHILDITEM -Recurse",
            "Get-ChildItem -Path crates/app/src/app_shell, crates/store/src, crates/ui_kit/src -Recurse -File | Select-Object -ExpandProperty FullName",
            "ls",
            "dir",
            "gci -Recurse -Filter *.rs",
            "ls crates\\ui_kit\\src",
            "Get-Content crates/app/src/main.rs -TotalCount 50",
            "Get-Content -Path README.md -Tail 20",
            "cat README.md",
            "type README.md",
            "gc Cargo.toml | Select-String version",
            "Select-String -Path crates\\*\\src\\*.rs -Pattern \"fn main\"",
            "Select-String 'fn main' crates/app/src/main.rs",
            "rg -n \"prompt_for_paths|open_directory|pick_folder|rfd\" crates/",
            "rg -n --no-heading -i foo",
            "rg -nA3 foo crates",
            "rg -e foo -e bar crates",
            "rg --files crates/ui_kit",
            "rg -g \"*.rs\" -t rust foo",
            "rg \"Sesión externa\" crates",
            "grep -rn foo crates",
            "grep -rn -e foo crates/app",
            "findstr /s /i \"foo\" *.rs",
            "findstr /c:\"hello world\" Cargo.toml",
            "Test-Path crates/app",
            "Test-Path -Path Cargo.toml -PathType Leaf",
            "Get-Item Cargo.toml",
            "Resolve-Path .",
            "where git",
            "where.exe git",
            "pwd",
            "Get-Location",
            "Write-Output \"hola\"",
            "echo hi",
            "Write-Host \"=== GIT LOG ===\"",
            "git status",
            "git status -s",
            "git status --porcelain=v1 -b",
            "git log --oneline -n 10",
            "git log -5",
            "git log -n5 --stat",
            "git --no-pager log -3",
            "git log --since=\"2 weeks ago\" --author=me -- crates/app",
            "git log --format=\"%h %s\" -10",
            "git diff --stat",
            "git diff HEAD~1 -- crates/app",
            "git diff --cached --name-only",
            "git show HEAD --stat",
            "git show HEAD:Cargo.toml",
            "git branch --list",
            "git branch -a",
            "git branch --show-current",
            "git ls-files",
            "git ls-files -o --exclude-standard",
            "git blame -L 10,20 crates/app/src/main.rs",
            "git rev-parse --show-toplevel",
            "git rev-parse --abbrev-ref HEAD",
            "Get-ChildItem | Sort-Object Length -Descending | Select-Object -First 5",
            "Get-ChildItem -Recurse -Filter *.rs | Select-String foo",
            "Get-ChildItem | Measure-Object",
            "rg foo | Measure-Object -Line",
            "rg foo | head -n 20",
            "rg foo | tail -5",
            "rg foo | wc -l",
            "Get-Content a.txt | Select-String x | Select-Object -First 3",
            "Get-ChildItem | Format-Table Name, Length -AutoSize",
            "Get-ChildItem | Out-String -Width 200",
            "git log -n 10; Write-Output \"x\"",
            "Write-Output a;",
            "Get-ChildItem;;Get-Location",
        ] {
            ok(c);
        }
    }

    #[test]
    fn the_real_run_8_command_with_the_cargo_registry_is_read_only() {
        ok("Get-ChildItem \"$env:USERPROFILE\\.cargo\\registry\\src\\*\\taffy-0.9.0\" | Select-Object -ExpandProperty FullName; Write-Host \"=== GIT LOG ===\"; git log -n 10 --oneline");
        ok("Get-Content \"$env:USERPROFILE\\.cargo\\registry\\src\\x\\taffy-0.9.0\\src\\lib.rs\"");
        ok("Get-Content $HOME/.cargo/registry/src/x/a.rs");
        ok("rg flex \"$env:CARGO_HOME\\registry\\src\"");
        ok("Get-ChildItem ~/.cargo/registry/src");
        // the registry is reachable only through that exact prefix
        no("Get-Content $env:USERPROFILE\\.ssh\\id_rsa");
        no("Get-Content \"$env:USERPROFILE\\.cargo\\registry\\src\\..\\..\\credentials.toml\"");
        no("Get-Content $env:USERPROFILE\\.cargo\\credentials.toml");
        no("Get-ChildItem $env:USERPROFILE");
        no("Get-ChildItem $env:USERPROFILE\\.cargo\\registry\\srcx");
        no("Get-ChildItem ~");
        no("Get-ChildItem ~/.cargo");
        // without a registry in scope the variable is just a variable
        let none = ReadScope {
            cwd: PathBuf::from(r"C:\proj"),
            ..ReadScope::default()
        };
        assert!(!is_read_only_command(
            "Get-ChildItem $env:USERPROFILE\\.cargo\\registry\\src",
            &none
        ));
    }

    #[test]
    fn writes_redirections_and_blocks_are_refused() {
        for c in [
            "Get-ChildItem > out.txt",
            "Get-ChildItem >> out.txt",
            "echo x > a.txt",
            "echo x 1> a.txt",
            "cat a < b",
            "Get-Content a | Out-File b",
            "Get-Content a | Tee-Object b",
            "Get-Content a | Set-Content b",
            "Set-Content a b",
            "Add-Content a b",
            "Remove-Item x",
            "rm x",
            "del x",
            "rd x",
            "Copy-Item a b",
            "Move-Item a b",
            "New-Item x",
            "mkdir x",
            "ni x",
            "sc x y",
            "Rename-Item a b",
            "Set-Location ..",
            "cd ..",
            "Get-ChildItem | ForEach-Object { $_ }",
            "Get-ChildItem | % { $_ }",
            "Get-ChildItem | Where-Object { $_.Length -gt 1 }",
            "Get-ChildItem | where Length -gt 1",
            "Get-ChildItem | foreach Name",
            "Select-Object -Property @{n='x';e={calc}}",
            "Write-Output $(calc)",
            "Write-Output \"$(calc)\"",
            "Write-Output `calc`",
            "echo $env:PATH",
            "echo \"$env:PATH\"",
            "echo $HOME",
            "Get-Content $env:APPDATA\\x",
            "& calc",
            "& 'C:\\x\\y.exe'",
            ".\\evil.exe",
            "./rg foo",
            "C:\\tools\\rg.exe foo",
            "rg.exe\\..\\x",
            "\"rg\" foo",
            "Invoke-Expression 'calc'",
            "iex 'calc'",
            "Invoke-WebRequest http://x",
            "Invoke-RestMethod http://x",
            "Invoke-Command -ScriptBlock x",
            "Invoke-Item .",
            "ii .",
            "Start-Process calc",
            "start calc",
            "powershell -c calc",
            "pwsh -Command calc",
            "powershell -EncodedCommand AAAA",
            "cmd /c dir",
            "cmd.exe /c dir",
            "python -c print(1)",
            "node -e 1",
            "bash -c ls",
            "sh -c ls",
            "wsl ls",
            "find . -exec rm {} ;",
            "find . -delete",
            "find . -name x",
            "sed -i s/a/b/ f",
            "sed -n 1p f",
            "awk 1 f",
            "xargs rm",
            "curl http://x",
            "cargo build",
            "cargo test",
            "npm install",
            "Get-Process",
            "Get-Date",
            "Get-Variable",
            "Get-Service",
            "Get-ItemProperty HKLM:\\x",
            "reg query HKLM",
            "tasklist",
            "whoami",
            "set",
            "env",
            "printenv",
            "Get-ChildItem && Remove-Item x",
            "Get-ChildItem || Remove-Item x",
            "Get-ChildItem & Remove-Item x",
            "git status & calc",
            "git status && git push",
            "echo a & echo b",
            "Get-ChildItem | Invoke-Expression",
            "Get-ChildItem | cmd",
            "echo calc | powershell",
            "rg foo | xargs rm",
            "Get-ChildItem | Set-Content x",
            "Get-ChildItem | Get-Content",
            "Get-ChildItem | Remove-Item",
            "Get-ChildItem |",
            "| Get-ChildItem",
            "Get-ChildItem --% x",
            "Write-Output @(1,2)",
            "Write-Output @{a=1}",
            "[Environment]::GetEnvironmentVariable('X')",
            "Write-Output [int]",
            "Write-Output %USERPROFILE%",
            "echo \"%USERPROFILE%\"",
            "echo 'x' # c",
            "echo a ^ b",
            "echo (1)",
            "echo {1}",
        ] {
            no(c);
        }
    }

    #[test]
    fn options_that_run_or_write_are_refused() {
        for c in [
            "rg --pre cmd foo",
            "rg --pre=cmd foo",
            "rg --hidden x",
            "rg -uu x",
            "rg -u x",
            "rg --no-ignore x",
            "rg -z x",
            "rg --search-zip x",
            "rg -f pats x",
            "rg --follow x",
            "rg -L x",
            "rg --pre-glob '*.x' x",
            "rg --hostname-bin x y",
            "rg --ignore-file x y",
            "rg --unknown x",
            "rg -A x foo",
            "grep -R foo .",
            "grep -f pats x",
            "grep --exclude-from=x foo",
            "findstr /f:list foo",
            "findstr /g:list foo",
            "findstr /d:c:\\ foo *",
            "git -c core.pager=calc log",
            "git -ccore.x=y status",
            "git -C .. status",
            "git --git-dir=..\\x log",
            "git --exec-path=x status",
            "git --paginate log",
            "git log --output=x",
            "git diff --output x",
            "git diff --output=x",
            "git diff --ext-diff",
            "git diff --textconv",
            "git diff --no-index a b",
            "git log -O file",
            "git log -Ofile",
            "git log --exec=x",
            "git log --open-files-in-pager",
            "git push",
            "git commit -m x",
            "git checkout x",
            "git reset --hard",
            "git stash",
            "git clean -fd",
            "git fetch",
            "git pull",
            "git remote",
            "git config --get user.name",
            "git config -l",
            "git tag -l",
            "git branch newbranch",
            "git branch -d x",
            "git branch -D x",
            "git branch -m a b",
            "git branch --set-upstream-to=x",
            "git blame --contents file x",
            "git blame -S revs x",
            "git rev-parse --git-path x",
            "git",
            "git --no-pager",
            "Get-Content a -Wait",
            "Get-Content -Path a -Stream x",
            "Get-ChildItem -Recurse -Attributes x",
            "Get-ChildItem -Path:x -Foo",
            "Get-ChildItem -Rec:true",
            "Select-String -Pattern x -Path a -AllMatches:1",
            "Select-Object -Property",
            "Write-Output hi -Foo",
            "Write-Host hi -Foo",
            "head -f a",
            "tail -f a",
            "tail --follow a",
            "sort -o x y",
        ] {
            no(c);
        }
    }

    #[test]
    fn paths_must_stay_inside_the_project() {
        for c in [
            "Get-Content ..\\secret.txt",
            "Get-Content a\\..\\..\\x",
            "Get-Content \"C:\\proj\\..\\x\"",
            "Get-Content C:\\Windows\\win.ini",
            "Get-Content C:\\proj2\\a.txt",
            "Get-Content \\\\server\\share\\x",
            "Get-Content //server/x",
            "Get-Content \\\\?\\C:\\x",
            "Get-Content \\\\.\\pipe\\x",
            "Get-ChildItem C:\\",
            "Get-ChildItem /",
            "Get-ChildItem \\",
            "Get-ChildItem \\Windows",
            "Get-ChildItem /etc",
            "Get-Content ~\\.ssh\\id_rsa",
            "Get-Content ~/x",
            "Get-ChildItem env:",
            "Get-ChildItem Env:\\",
            "Get-ChildItem HKLM:\\",
            "Get-ChildItem Cert:\\",
            "Get-ChildItem variable:",
            "Get-Content CON",
            "Get-Content NUL",
            "Get-Content con.txt",
            "Get-Content COM1",
            "Get-Content file.txt:secret",
            "Get-Content C:foo",
            "Get-Content C:",
            "ls ...",
            "ls a.",
            "ls \"a \"",
            "Get-Content -Path:..\\x",
            "Get-Content -LiteralPath ..\\x",
            "rg foo ..",
            "rg foo ../other",
            "rg foo C:\\",
            "git log -- ..\\x",
            "git show HEAD:..\\x",
            "git diff ..\\a",
            "Test-Path ..\\x",
            "Resolve-Path ..",
            "Get-Item ..",
            "tail -n 5 ..\\x",
            "wc -l ..\\x",
        ] {
            no(c);
        }
        // a relative or absolute path inside is fine, whatever the case or the separator
        ok("Get-Content C:\\proj\\a.txt");
        ok("Get-Content c:/PROJ/a.txt");
        ok("Get-Content \"C:\\proj\\sub dir\\a.txt\"");
        ok("Get-Content .\\a.txt");
        ok("Get-ChildItem C:\\proj");
        ok("Get-ChildItem .");
    }

    #[test]
    fn credential_files_are_refused_as_credentials() {
        for c in [
            "Get-Content .env",
            "cat .env.local",
            "type id_rsa",
            "rg foo .ssh",
            "Get-Content .aws\\credentials",
            "Get-Content .ssh\\config",
            "git show HEAD:.env",
            "git show HEAD:.ssh/id_rsa",
            "git log -p -- .env",
            "git diff -- secrets.yml",
            "Get-Content .npmrc",
            "Get-Content .netrc",
            "cat secrets.json",
            "Get-Content \".ENV\"",
            "Get-Content .git/config",
            "Get-Content .git\\config",
            "cat server.pem",
            "cat key.ppk",
            "Get-Content -Path:.env",
            "Get-Content -Path .env",
            "Get-Content -LiteralPath .env",
            "type 'C:\\proj\\.env'",
            "rg foo .env",
            "Select-String x -Path .env",
            "Select-String -Pattern x -Path sub\\.env.production",
            "Get-Content a,.env",
            "Get-Content .e*",
            "Get-Content *",
            "Get-Content .*",
            "Get-Content *.pem",
            "Get-Content id_*",
            "Get-Content .s*\\id_rsa",
            "rg foo crates\\*",
            "rg foo .s*",
            "Select-String foo *",
            "Get-ChildItem | Select-String foo",
            "Get-ChildItem -Recurse | Select-String foo",
            "Get-ChildItem -Filter * | Select-String foo",
            "Get-ChildItem -Filter *.* | Select-String foo",
            "Get-ChildItem -Include .env | Select-String foo",
            "Get-ChildItem -Filter .env",
            "Get-Item .env",
            "Test-Path .env",
        ] {
            no_cred(c);
        }
        // names that only look similar are fine
        ok("Get-Content .env.example");
        ok("Get-Content .env.sample");
        ok("Get-Content environment.rs");
        ok("Get-Content crates\\*\\src\\*.rs");
        ok("rg foo crates\\*\\src");
        ok("Get-ChildItem *");
        ok("Get-ChildItem -Recurse");
        ok("rg \"load_dotenv\" src");
        ok("rg \"\\.env\" src");
    }

    #[test]
    fn quoting_and_unicode_tricks_are_refused() {
        for c in [
            // smart quotes and dashes are quotes and dashes for PowerShell
            "Get-Content \u{201c}.env\u{201d}",
            "Get-Content \u{2018}.env\u{2019}",
            "Get-ChildItem \u{2013}Recurse",
            "Get-ChildItem \u{2014}Recurse",
            "Get-ChildItem\u{200b}",
            "Get-ChildItem\u{a0}-Recurse",
            "Get-ChildItem\u{2028}Remove-Item x",
            "Get-Content a\u{85}b",
            "Get-Content \u{202e}txt.exe",
            "Get-ChildItem\u{feff}",
            "echo \u{1f600}",
            // doubled and escaped quotes: shells disagree about where the string ends
            "rg \"a\"\";calc;\"\"b\"",
            "rg 'a'';calc;''b'",
            "rg \"a\\\" ; calc ; \\\"\"",
            "rg a\\\"b",
            "echo \"unterminated",
            "echo 'unterminated",
            // control characters and new lines
            "Get-ChildItem\nRemove-Item x",
            "Get-ChildItem\r\nRemove-Item x",
            "Get-ChildItem\rRemove-Item x",
            "Get-ChildItem\u{0b}Remove-Item x",
            "Get-ChildItem\u{0c}Remove-Item x",
            "Get-ChildItem\0",
            "Get-ChildItem\u{1b}[31m",
            // cmd does not quote with '
            "rg 'a|b'",
            "rg 'a&b'",
            "rg 'a>b' x",
            "rg 'a^b'",
            "rg \"a$b\"",
            "rg \"a`b\"",
            "rg \"%PATH%\"",
            "rg \"%h%\"",
            // empty / cut
            "",
            "   ",
            ";",
            "Get-ChildItem …",
            "Get-ChildItem ...",
        ] {
            no(c);
        }
        // the safe forms of the same things
        ok("rg \"a|b\"");
        ok("rg 'a b'");
        ok("rg \"a'b\"");
        ok("rg 'a\"b'");
        ok("rg \"\" src");
        ok("rg '$x' src");
        ok("Get-ChildItem\tsrc");
        ok("rg ñandú src");
    }

    #[test]
    fn an_over_long_command_is_refused() {
        let long = format!("Write-Output {}", "a".repeat(MAX_COMMAND_CHARS));
        no(&long);
    }

    #[test]
    fn denial_reasons_are_spanish_and_say_what_is_wrong() {
        let d = read_only_verdict("Remove-Item x", &scope()).unwrap_err();
        assert!(d.reason.contains("Remove-Item"), "{}", d.reason);
        let d = read_only_verdict("Get-ChildItem > a", &scope()).unwrap_err();
        assert!(d.reason.contains("redirige"), "{}", d.reason);
        let d = read_only_verdict("Get-Content .env", &scope()).unwrap_err();
        assert!(d.credential && d.reason.contains(".env"), "{}", d.reason);
        let d = read_only_verdict("Get-Content ..\\x", &scope()).unwrap_err();
        assert!(!d.credential);
    }

    #[test]
    fn the_credential_rules_are_shared() {
        assert!(credential_path(".env").is_some());
        assert!(credential_path("C:\\x\\.ssh\\id_rsa").is_some());
        assert!(credential_path("--key-file=.npmrc").is_some());
        assert!(credential_path(".env.example").is_none());
        assert!(credential_path("src/lib.rs").is_none());
        assert!(credential_path(".git/config").is_some());
        assert!(credential_path(".git/HEAD").is_none());
        assert!(credential_in_token("HEAD:.env").is_some());
        assert!(credential_in_token("a,.ssh/x").is_some());
        assert!(credential_in_token("HEAD:src/lib.rs").is_none());
        assert!(wildcard_may_hit_credential("*"));
        assert!(wildcard_may_hit_credential(".e*"));
        assert!(wildcard_may_hit_credential("*.pem"));
        assert!(!wildcard_may_hit_credential("*.rs"));
        assert!(!wildcard_may_hit_credential("main.*"));
    }

    #[test]
    fn option_terminator_and_option_order_do_not_hide_paths() {
        ok("grep -e foo -- src");
        no("grep -e foo -- ../x");
        no("grep foo -- ../x");
        // `-e` after the first word: that word is a path, not the pattern
        no("rg ../../secret -e x");
        no("rg ../../secret -e x src");
        ok("rg src/main.rs -e x");
        no(r"Select-String ..\x -Pattern y");
        // quoted option-looking words are options for native programs, values for cmdlets
        no("rg \"--pre=calc\" foo");
        no("rg --pre=\"calc\" foo");
        no("git \"-c\" x log");
        no("git log \"--output=x\"");
    }
