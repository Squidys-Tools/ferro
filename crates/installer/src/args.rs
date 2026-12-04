use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub silent: bool,
    pub target: Option<PathBuf>,
    pub desktop_shortcut: bool,
    pub uninstall: bool,
    pub delete_data: bool,
    pub copied_uninstaller: bool,
}

/// Parses NSIS-style switches. `/D` may be `/D=C:\path` or `/D C:\path`; a separate `/D` consumes the rest of the line so unquoted paths with spaces work.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let lower = arg.to_ascii_lowercase();
        match lower.as_str() {
            "/s" | "-s" => out.silent = true,
            "/desktop" => out.desktop_shortcut = true,
            "/uninstall" => out.uninstall = true,
            "/delete-data" => out.delete_data = true,
            "/copied" => out.copied_uninstaller = true,
            "/d" => {
                if i + 1 >= args.len() {
                    return Err("/D needs a target directory".to_string());
                }
                out.target = Some(PathBuf::from(args[i + 1..].join(" ")));
                return Ok(out);
            }
            _ => {
                if let Some(rest) = arg.get(3..).filter(|_| lower.starts_with("/d=")) {
                    if rest.is_empty() {
                        return Err("/D needs a target directory".to_string());
                    }
                    out.target = Some(PathBuf::from(rest));
                } else {
                    return Err(format!("unknown installer argument {arg:?}"));
                }
            }
        }
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strings(args: &[&str]) -> Result<Args, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_silent_target_and_uninstall_flags() {
        let args = parse_strings(&["/S", "/D=C:\\Test Dir\\Ferro", "/desktop"]).expect("parse");
        assert!(args.silent);
        assert_eq!(args.target, Some(PathBuf::from("C:\\Test Dir\\Ferro")));
        assert!(args.desktop_shortcut);
        assert!(!args.uninstall);

        let args = parse_strings(&["/uninstall", "/delete-data", "/s"]).expect("parse");
        assert!(args.uninstall);
        assert!(args.delete_data);
        assert!(args.silent);
    }

    #[test]
    fn separate_d_consumes_the_rest_of_the_command_line() {
        let args = parse_strings(&["/S", "/D", "C:\\Test", "Dir with spaces"]).expect("parse");
        assert_eq!(args.target, Some(PathBuf::from("C:\\Test Dir with spaces")));
    }

    #[test]
    fn rejects_unknown_arguments() {
        assert!(parse_strings(&["/bogus"]).is_err());
        assert!(parse_strings(&["/D"]).is_err());
    }
}
