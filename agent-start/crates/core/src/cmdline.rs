//! Split a raw Windows command line into arguments the way `CommandLineToArgvW` (and psutil's `cmdline()`) does, so
//! rules that read single arguments (an engine's `cmdline[0]`, a `--port` value) see what Python sees.
//!
//! Rules (documented MSVCRT/CommandLineToArgvW behaviour):
//! * the first argument (the program) ends at the first space or tab outside quotes; quotes only toggle, and
//!   backslashes are literal there;
//! * later arguments: `2n` backslashes before a `"` give `n` backslashes and the quote toggles quoting; `2n+1`
//!   backslashes before a `"` give `n` backslashes and a literal `"`; backslashes not before a quote are literal;
//!   inside quotes, `""` gives a literal `"`;
//! * spaces and tabs outside quotes separate arguments.

pub fn split_windows(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    // the program name
    let mut prog = String::new();
    let mut quoted = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && (c == ' ' || c == '\t') {
            break;
        } else {
            prog.push(c);
        }
        i += 1;
    }
    out.push(prog);
    // the arguments
    loop {
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut arg = String::new();
        let mut quoted = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                let mut n = 0;
                while i < chars.len() && chars[i] == '\\' {
                    n += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    arg.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 == 1 {
                        arg.push('"');
                        i += 1;
                    }
                } else {
                    arg.extend(std::iter::repeat_n('\\', n));
                }
                continue;
            }
            if c == '"' {
                if quoted && i + 1 < chars.len() && chars[i + 1] == '"' {
                    arg.push('"');
                    i += 2;
                    continue;
                }
                quoted = !quoted;
                i += 1;
                continue;
            }
            if !quoted && (c == ' ' || c == '\t') {
                break;
            }
            arg.push(c);
            i += 1;
        }
        out.push(arg);
    }
    if out.len() == 1 && out[0].is_empty() && line.trim().is_empty() {
        return Vec::new();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::split_windows as s;

    #[test]
    fn quoted_program_with_spaces() {
        // the reviewer's case: a quoted path with spaces stays one argument, quotes removed
        assert_eq!(s(r#""C:\Program Files\llama\llama-server.exe" -m x"#),
                   vec![r"C:\Program Files\llama\llama-server.exe", "-m", "x"]);
    }

    #[test]
    fn backslash_and_quote_rules() {
        assert_eq!(s(r#"a.exe "a b" c"#), vec!["a.exe", "a b", "c"]);
        assert_eq!(s(r#"a.exe \"x\""#), vec!["a.exe", r#""x""#]);           // 2n+1: literal quote
        assert_eq!(s(r#"a.exe \\"x y" z"#), vec!["a.exe", r"\x y", "z"]);   // 2n: n backslashes, quote toggles
        assert_eq!(s(r"a.exe C:\dir\ x"), vec!["a.exe", r"C:\dir\", "x"]);  // not before a quote: literal
        assert_eq!(s(r#"a.exe "say ""hi""""#), vec!["a.exe", r#"say "hi""#]); // "" inside quotes
        assert_eq!(s("a.exe\t-p\t\t8080"), vec!["a.exe", "-p", "8080"]);
    }

    #[test]
    fn program_name_keeps_backslashes() {
        assert_eq!(s(r"C:\x\python.exe C:\S\serve\server.py --port 8080"),
                   vec![r"C:\x\python.exe", r"C:\S\serve\server.py", "--port", "8080"]);
        assert_eq!(s(r#""C:\a b\py.exe""#), vec![r"C:\a b\py.exe"]);
    }

    #[test]
    fn empty() {
        assert!(s("").is_empty());
        assert!(s("   ").is_empty());
    }
}
