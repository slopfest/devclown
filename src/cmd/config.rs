// SPDX-License-Identifier: MIT

//! `devclown config`: ask for the settings the other commands fall back on,
//! and put them on file.

use std::env;
use std::io::{self, BufRead, IsTerminal, Write};

use anyhow::{Context, Result, bail};

use super::{tidy_user, unusable, user_name};
use crate::auth::API_KEY_VAR;
use crate::config::{self, Config};

/// `user` is what `--user` says, if anything.
pub fn run(user: Option<&str>) -> Result<()> {
    // Settings that cannot be read are no reason not to write new ones.
    let current = match config::load() {
        Ok(config) => config.clone(),
        Err(err) => {
            eprintln!("devclown: {err:#}; starting from nothing");
            Config::default()
        }
    };
    let env_key = env::var(API_KEY_VAR).ok();
    let env_key = env_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    // Who the other commands would take the user to be right now.
    let default_user = user_name(user.or(current.user())).ok();

    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let mut asking = Asking {
        input: &mut stdin.lock(),
        output: &mut io::stderr(),
        terminal,
    };
    let settings = interview(&mut asking, env_key, &current, default_user.as_deref())?;
    let path = config::save(&settings)?;
    println!("wrote {}", path.display());
    Ok(())
}

/// Somebody to put the questions to.
struct Asking<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
    /// Whether the answers are typed at a terminal, where a secret is typed
    /// blind and Enter moves to the next line by itself.
    terminal: bool,
}

impl Asking<'_> {
    /// One answer, trimmed; `None` when there is nobody answering any more.
    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        write!(self.output, "{question}")?;
        self.output.flush()?;
        let mut answer = String::new();
        let read = self
            .input
            .read_line(&mut answer)
            .context("reading the answer")?;
        if !self.terminal {
            writeln!(self.output)?;
        }
        Ok((read > 0).then(|| answer.trim().to_string()))
    }

    /// The same, for an answer that should not end up on screen.
    fn ask_secret(&mut self, question: &str) -> Result<Option<String>> {
        if !self.terminal {
            return self.ask(question);
        }
        let answer = rpassword::prompt_password(question).context("reading the answer")?;
        Ok(Some(answer.trim().to_string()))
    }
}

/// Asks for each setting, offering what would be used anyway as the answer
/// that Enter alone gives.
fn interview(
    asking: &mut Asking,
    env_key: Option<&str>,
    current: &Config,
    default_user: Option<&str>,
) -> Result<Config> {
    let (default_key, offer) = match (env_key, current.api_key()) {
        (Some(key), _) => (Some(key), format!("the one in ${API_KEY_VAR}")),
        (None, Some(key)) => (Some(key), "the one already saved".to_string()),
        (None, None) => (None, "none: use the ibmcloud CLI login".to_string()),
    };
    let key = asking
        .ask_secret(&format!("IBM Cloud API key [{offer}]: "))?
        .filter(|answer| !answer.is_empty())
        .or_else(|| default_key.map(str::to_string));

    let question = match default_user {
        Some(user) => format!("User [{user}]: "),
        None => "User: ".to_string(),
    };
    let user = loop {
        let answer = asking.ask(&question)?;
        let over = answer.is_none();
        let raw = answer
            .filter(|answer| !answer.is_empty())
            .or_else(|| default_user.map(str::to_string))
            .unwrap_or_default();
        let user = tidy_user(&raw);
        match unusable(&user) {
            None => {
                if user != raw {
                    writeln!(
                        asking.output,
                        "{raw:?} becomes {user}, to go into resource names and be the login"
                    )?;
                }
                break user;
            }
            // Asking again takes somebody to answer.
            Some(why) if over => bail!("user {raw:?} {why}"),
            Some(why) => writeln!(asking.output, "{raw:?} {why}")?,
        }
    };

    Ok(Config {
        ibm_cloud_api_key: key,
        user: Some(user),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const ENV_KEY: &str = "0123abcd-from-the-environment";
    const SAVED_KEY: &str = "0123abcd-saved-earlier";

    fn saved(key: Option<&str>) -> Config {
        Config {
            ibm_cloud_api_key: key.map(str::to_string),
            user: None,
        }
    }

    /// Runs the questions against canned answers; gives the settings and
    /// everything that was printed.
    fn answered(
        answers: &str,
        env_key: Option<&str>,
        current: &Config,
        default_user: Option<&str>,
    ) -> (Result<Config>, String) {
        let mut input = Cursor::new(answers.as_bytes().to_vec());
        let mut output = Vec::new();
        let mut asking = Asking {
            input: &mut input,
            output: &mut output,
            terminal: false,
        };
        let settings = interview(&mut asking, env_key, current, default_user);
        (settings, String::from_utf8(output).unwrap())
    }

    #[test]
    fn enter_keeps_what_would_be_used_anyway() {
        let (settings, printed) = answered(
            "\n\n",
            Some(ENV_KEY),
            &saved(Some(SAVED_KEY)),
            Some("alice"),
        );
        let settings = settings.unwrap();
        assert_eq!(settings.api_key(), Some(ENV_KEY));
        assert_eq!(settings.user(), Some("alice"));
        assert!(
            printed.contains("[the one in $IBMCLOUD_API_KEY]"),
            "{printed}"
        );
        assert!(printed.contains("User [alice]: "), "{printed}");

        let (settings, printed) = answered("\n\n", None, &saved(Some(SAVED_KEY)), Some("alice"));
        assert_eq!(settings.unwrap().api_key(), Some(SAVED_KEY));
        assert!(printed.contains("[the one already saved]"), "{printed}");

        let (settings, printed) = answered("\n\n", None, &saved(None), Some("alice"));
        assert_eq!(settings.unwrap().api_key(), None);
        assert!(
            printed.contains("[none: use the ibmcloud CLI login]"),
            "{printed}"
        );
    }

    #[test]
    fn takes_what_is_typed() {
        let (settings, printed) = answered(
            "  0123abcd-typed  \nBob.Smith\n",
            Some(ENV_KEY),
            &saved(Some(SAVED_KEY)),
            Some("alice"),
        );
        let settings = settings.unwrap();
        assert_eq!(settings.api_key(), Some("0123abcd-typed"));
        assert_eq!(settings.user(), Some("bobsmith"));
        assert!(
            printed.contains("\"Bob.Smith\" becomes bobsmith"),
            "{printed}"
        );
    }

    #[test]
    fn never_prints_a_key() {
        for answers in ["\n\n", "0123abcd-typed\n\n"] {
            let (_, printed) = answered(
                answers,
                Some(ENV_KEY),
                &saved(Some(SAVED_KEY)),
                Some("alice"),
            );
            assert!(!printed.contains("0123abcd"), "{printed}");
        }
    }

    #[test]
    fn asks_again_for_a_user_that_will_not_do() {
        let (settings, printed) =
            answered("\nroot\n9lives\nbob\n", None, &saved(None), Some("alice"));
        assert_eq!(settings.unwrap().user(), Some("bob"));
        assert!(
            printed.contains("\"root\" is a system account"),
            "{printed}"
        );
        assert!(
            printed.contains("\"9lives\" does not start with a letter"),
            "{printed}"
        );
        assert_eq!(printed.matches("User [alice]: ").count(), 3);
    }

    #[test]
    fn asks_for_a_user_when_there_is_none_to_offer() {
        let (settings, printed) = answered("\n\nbob\n", None, &saved(None), None);
        assert_eq!(settings.unwrap().user(), Some("bob"));
        assert_eq!(printed.matches("User: ").count(), 2);
    }

    #[test]
    fn gives_up_when_the_answers_run_out() {
        // Nothing to read at all: the defaults do, if there are any.
        let (settings, _) = answered("", Some(ENV_KEY), &saved(None), Some("alice"));
        let settings = settings.unwrap();
        assert_eq!(
            (settings.api_key(), settings.user()),
            (Some(ENV_KEY), Some("alice"))
        );

        let (settings, _) = answered("", None, &saved(None), None);
        assert!(settings.is_err());
        let (settings, _) = answered("\nroot\n", None, &saved(None), None);
        assert!(settings.is_err());
    }
}
