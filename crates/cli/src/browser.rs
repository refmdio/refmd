//! Opening the sign-in address in the system browser.

/// The program and arguments that open `url` on `os`, as named by
/// `std::env::consts::OS`. The address is one argument and is not
/// interpreted by a shell.
pub fn command(os: &str, url: &str) -> (&'static str, Vec<String>) {
    match os {
        "macos" => ("open", vec![url.to_owned()]),
        // `cmd /C start` would split the address at `&`.
        "windows" => (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()],
        ),
        _ => ("xdg-open", vec![url.to_owned()]),
    }
}

/// Opens `url`, an http or https address, and returns whether the browser
/// was started.
pub fn open(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return false;
    }
    let (program, arguments) = command(std::env::consts::OS, url);
    std::process::Command::new(program)
        .args(arguments)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_the_address_as_one_argument() {
        let url = "https://refmd.example/oauth/authorize?client_id=refmd-cli&state=a&scope=b";
        let (program, arguments) = command("windows", url);
        assert_eq!(program, "rundll32");
        assert_eq!(arguments, ["url.dll,FileProtocolHandler", url]);
        assert_eq!(command("macos", url), ("open", vec![url.to_owned()]));
        assert_eq!(command("linux", url), ("xdg-open", vec![url.to_owned()]));
        assert!(!open("file:///etc/passwd"));
        assert!(!open("javascript:alert(1)"));
    }
}
