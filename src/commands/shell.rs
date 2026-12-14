//! Shell integration, completions, and the manual page.

use std::io::Write;

use clap::CommandFactory;
use color_eyre::Result;

use crate::cli::{Cli, InitShell};

/// The `grav` wrapper function for `shell`.
pub fn init_script(shell: InitShell) -> &'static str {
    match shell {
        InitShell::Bash => include_str!("../shell/grav.bash"),
        InitShell::Zsh => include_str!("../shell/grav.zsh"),
        InitShell::Fish => include_str!("../shell/grav.fish"),
    }
}

pub fn init(shell: InitShell, output: &mut impl Write) -> Result<()> {
    emit(init_script(shell).as_bytes(), output)
}

pub fn completions(shell: clap_complete::Shell, output: &mut impl Write) -> Result<()> {
    // `clap_complete::generate` panics when a write fails, so a reader that
    // closes early (`grav completions fish | head`) must not reach it.
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "grav", &mut script);
    emit(&script, output)
}

pub fn man(output: &mut impl Write) -> Result<()> {
    let mut page = Vec::new();
    clap_mangen::Man::new(Cli::command()).render(&mut page)?;
    emit(&page, output)
}

/// Write `text` and flush, so that a closed pipe is reported here.
fn emit(text: &[u8], output: &mut impl Write) -> Result<()> {
    output.write_all(text)?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::ValueEnum;

    #[test]
    fn wrappers_invoke_the_binary_not_themselves() {
        for shell in InitShell::value_variants() {
            let script = init_script(*shell);
            assert!(
                script.contains("GRAVITYFILE_CWD_FILE=\"$tmp\" command grav "),
                "{shell:?}"
            );
            assert!(!script.contains("gravityfile --cwd-file"), "{shell:?}");
            // A flag would make clap read the subcommand as a directory.
            assert!(!script.contains("--cwd-file"), "{shell:?}");
        }
    }

    #[test]
    fn completions_and_manual_mention_every_command() {
        let mut output = Vec::new();
        completions(clap_complete::Shell::Zsh, &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        for command in ["scan", "duplicates", "age", "export", "init"] {
            assert!(text.contains(command), "{command}");
        }
        assert!(!text.contains("__plugin-worker"));
        let mut output = Vec::new();
        man(&mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.starts_with(".ie"), "{}", &text[..40]);
        assert!(text.contains("grav\\-scan") || text.contains("scan"));
    }
}
