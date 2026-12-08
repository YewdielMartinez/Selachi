use super::*;

fn has_percent_var(s: &str) -> bool {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '%' {
            let mut j = i + 1;
            while j < b.len()
                && (b[j].is_alphanumeric() || matches!(b[j], '_' | '~' | ':' | '(' | ')'))
            {
                j += 1;
            }
            if j < b.len() && b[j] == '%' && j > i + 1 {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub(super) fn lex(text: &str) -> Verdict<Vec<Seg>> {
    if has_percent_var(text) {
        return deny("usa una variable de entorno (%NOMBRE%), que no se puede resolver");
    }
    let chars: Vec<char> = text.chars().collect();
    let mut segs: Vec<Seg> = Vec::new();
    let mut toks: Vec<Tok> = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut quoted = false;
    let mut lead_quoted = false;
    let mut quote: Option<char> = None;
    let mut prev: char = ' ';
    let mut i = 0usize;
    macro_rules! flush {
        () => {
            if in_tok {
                toks.push(Tok {
                    text: std::mem::take(&mut cur),
                    quoted,
                    lead_quoted,
                });
            }
            in_tok = false;
            quoted = false;
            lead_quoted = false;
        };
    }
    while i < chars.len() {
        let c = chars[i];
        // characters that are never fine
        if (c as u32) < 0x20 && c != '\t' || c == '\u{7f}' {
            return deny("contiene saltos de línea o caracteres de control");
        }
        if !c.is_ascii() && !c.is_alphanumeric() {
            return deny(
                "contiene un carácter especial no ASCII (comillas o guiones tipográficos)",
            );
        }
        match quote {
            Some(q) => {
                if c == q {
                    if prev == '\\' {
                        return deny("contiene una comilla escapada con barra invertida");
                    }
                    if chars.get(i + 1) == Some(&q) {
                        return deny("contiene comillas dobladas, que cada shell lee distinto");
                    }
                    quote = None;
                } else {
                    if c == '`' || (q == '"' && c == '$') {
                        return deny("expande variables o escapes (`$` o acento grave)");
                    }
                    if q == '\'' && matches!(c, '|' | '&' | '<' | '>' | '^') {
                        return deny(
                            "usa | & < > ^ entre comillas simples (cmd no las respeta); usa comillas dobles",
                        );
                    }
                    cur.push(c);
                }
            }
            None => match c {
                ' ' | '\t' => {
                    flush!();
                }
                '"' | '\'' => {
                    if prev == '\\' {
                        return deny("contiene una comilla escapada con barra invertida");
                    }
                    if !in_tok {
                        lead_quoted = true;
                    }
                    if !in_tok {
                        lead_quoted = true;
                    }
                    quote = Some(c);
                    quoted = true;
                    in_tok = true;
                }
                ';' => {
                    flush!();
                    segs.push(Seg {
                        toks: std::mem::take(&mut toks),
                        sep: Sep::Semi,
                    });
                }
                '|' => {
                    if chars.get(i + 1) == Some(&'|') {
                        return deny("encadena comandos con ||");
                    }
                    flush!();
                    segs.push(Seg {
                        toks: std::mem::take(&mut toks),
                        sep: Sep::Pipe,
                    });
                }
                ',' => {
                    flush!();
                }
                '&' | '<' | '>' => return deny("redirige o encadena con & < >"),
                '(' | ')' | '{' | '}' => {
                    return deny("usa bloques, grupos o subexpresiones ( ) { }")
                }
                '`' | '$' | '@' | '^' | '%' | '#' | '[' | ']' => {
                    return deny(
                        "usa variables, escapes o sintaxis de PowerShell ($ ` @ ^ % # [ ])",
                    )
                }
                _ => {
                    cur.push(c);
                    in_tok = true;
                }
            },
        }
        prev = c;
        i += 1;
    }
    if quote.is_some() {
        return deny("tiene comillas sin cerrar");
    }
    if in_tok {
        toks.push(Tok {
            text: cur,
            quoted,
            lead_quoted,
        });
    }
    segs.push(Seg {
        toks,
        sep: Sep::End,
    });
    if segs
        .iter()
        .flat_map(|s| &s.toks)
        .any(|t| !t.quoted && t.text == "--%")
    {
        return deny("usa --% (deja de analizar el comando)");
    }
    if segs
        .iter()
        .flat_map(|s| &s.toks)
        .any(|t| t.text.contains("::"))
    {
        return deny("accede a miembros estáticos con ::");
    }
    Ok(segs)
}

/// Group the segments in `;`-separated pipelines.
pub(super) fn split_pipelines(segs: Vec<Seg>) -> Vec<Vec<Vec<Tok>>> {
    let mut out: Vec<Vec<Vec<Tok>>> = Vec::new();
    let mut cur: Vec<Vec<Tok>> = Vec::new();
    for s in segs {
        let end = s.sep != Sep::Pipe;
        cur.push(s.toks);
        if end {
            // a pipeline made only of empty segments (`;;`, trailing `;`) is nothing
            if cur.iter().any(|t| !t.is_empty()) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.iter().any(|t| !t.is_empty()) {
        out.push(cur);
    }
    out
}
