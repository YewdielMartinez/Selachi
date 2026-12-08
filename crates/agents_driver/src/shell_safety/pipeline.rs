use super::*;
use super::args::*;
use super::git::*;

// ---- programs and pipelines ------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prog {
    List,
    Content,
    SelStr,
    TestPath,
    GetItem,
    Resolve,
    Pwd,
    Where,
    Write,
    Select,
    Sort,
    Measure,
    Format,
    OutString,
    Head,
    Wc,
    Rg,
    Grep,
    FindStr,
    Git,
}

fn program(name: &str) -> Option<Prog> {
    let l = name.to_ascii_lowercase();
    let l = l.strip_suffix(".exe").unwrap_or(&l);
    Some(match l {
        "get-childitem" | "gci" | "ls" | "dir" => Prog::List,
        "get-content" | "gc" | "cat" | "type" => Prog::Content,
        "select-string" | "sls" => Prog::SelStr,
        "test-path" => Prog::TestPath,
        "get-item" | "gi" => Prog::GetItem,
        "resolve-path" | "rvpa" => Prog::Resolve,
        "pwd" | "get-location" | "gl" => Prog::Pwd,
        "where" => Prog::Where,
        "write-output" | "write-host" | "echo" => Prog::Write,
        "select-object" | "select" => Prog::Select,
        "sort-object" | "sort" => Prog::Sort,
        "measure-object" | "measure" => Prog::Measure,
        "format-table" | "ft" | "format-list" | "fl" | "format-wide" | "fw" => Prog::Format,
        "out-string" => Prog::OutString,
        "head" | "tail" => Prog::Head,
        "wc" => Prog::Wc,
        "rg" => Prog::Rg,
        "grep" => Prog::Grep,
        "findstr" => Prog::FindStr,
        "git" => Prog::Git,
        _ => return None,
    })
}

fn is_consumer(p: Prog) -> bool {
    matches!(
        p,
        Prog::Select
            | Prog::Sort
            | Prog::Measure
            | Prog::Format
            | Prog::OutString
            | Prog::SelStr
            | Prog::Rg
            | Prog::Grep
            | Prog::FindStr
            | Prog::Head
            | Prog::Wc
    )
}

pub(super) fn check_pipeline(pipeline: &[Vec<Tok>], scope: &ReadScope) -> Verdict<()> {
    // filters of the last file lister seen (Select-String over its objects reads the files)
    let mut lister: Option<Vec<String>> = None;
    for (idx, seg) in pipeline.iter().enumerate() {
        let Some(first) = seg.first() else {
            return deny("hay un `|` sin comando");
        };
        if first.quoted {
            return deny("el programa va entre comillas");
        }
        let name = first.text.as_str();
        if name.contains(['\\', '/', ':']) || name.starts_with('.') {
            return deny(format!(
                "`{}` se lanza por ruta; solo se permiten programas de consulta por su nombre",
                short(name)
            ));
        }
        let Some(prog) = program(name) else {
            return deny(format!(
                "`{}` no es un comando de consulta permitido",
                short(name)
            ));
        };
        if idx > 0 && !is_consumer(prog) {
            return deny(format!(
                "`{}` no puede recibir datos por tubería en solo lectura",
                short(name)
            ));
        }
        let args = &seg[1..];
        let parsed = match prog {
            Prog::Git => check_git(args, scope)?,
            Prog::List => parse_args(&PS_LIST, args, scope)?,
            Prog::Content => parse_args(&PS_CONTENT, args, scope)?,
            Prog::SelStr => parse_args(&PS_SELSTR, args, scope)?,
            Prog::TestPath => parse_args(&PS_TESTPATH, args, scope)?,
            Prog::GetItem => parse_args(&PS_GETITEM, args, scope)?,
            Prog::Resolve => parse_args(&PS_RESOLVE, args, scope)?,
            Prog::Pwd => parse_args(&PS_NONE, args, scope)?,
            Prog::Where => parse_args(&WHERE, args, scope)?,
            Prog::Write => parse_args(&PS_WRITE, args, scope)?,
            Prog::Select => parse_args(&PS_SELECT, args, scope)?,
            Prog::Sort => parse_args(&PS_SORT, args, scope)?,
            Prog::Measure => parse_args(&PS_MEASURE, args, scope)?,
            Prog::Format => parse_args(&PS_FORMAT, args, scope)?,
            Prog::OutString => parse_args(&PS_OUTSTRING, args, scope)?,
            Prog::Head => parse_args(&PX_HEAD, args, scope)?,
            Prog::Wc => parse_args(&PX_WC, args, scope)?,
            Prog::Rg => parse_args(&RG, args, scope)?,
            Prog::Grep => parse_args(&GREP, args, scope)?,
            Prog::FindStr => parse_args(&FINDSTR, args, scope)?,
        };
        if matches!(prog, Prog::List | Prog::GetItem) {
            lister = Some(parsed.filters.clone());
        }
        if prog == Prog::SelStr && parsed.paths == 0 {
            if let Some(filters) = &lister {
                let safe = !filters.is_empty()
                    && filters
                        .iter()
                        .all(|f| !wildcard_may_hit_credential(f.trim()));
                if !safe {
                    return Err(Denial {
                        reason: "Select-String sobre los archivos de Get-ChildItem leería también \
                                 archivos de credenciales; limita con -Filter (por ejemplo *.rs)"
                            .into(),
                        credential: true,
                    });
                }
            }
        }
    }
    Ok(())
}
