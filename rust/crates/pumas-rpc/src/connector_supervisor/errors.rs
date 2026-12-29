//! What went wrong with a connector, and what each error was about. An error
//! is over when that same thing succeeds, and never because something else
//! did: being online says nothing about settings that could not be saved.

/// The connector's code, the message and the time.
pub(super) type Reported = (Option<String>, String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum About {
    /// Saving or reading the connector's settings.
    Settings,
    /// Taking the connector and what it shares into the access policy.
    Access,
    /// The usage ledger.
    Usage,
    /// The library's models.
    Library,
    /// The served models.
    Served,
    /// The models the running connector's listener lists.
    Models,
    /// The box token in the keychain.
    Token,
    /// An attempt to enrol.
    Enrolment,
    /// Starting the connector and getting it online.
    Connection,
    /// The connector reaching Pumas's listener.
    Engine,
    /// What the connector writes: lines Pumas cannot read, and errors with a
    /// code its manifest does not list. No later success disproves these.
    Output,
    /// Signalling the connector, and the record of its process.
    Process,
}

/// The errors that are not over, one for each thing, the newest last.
#[derive(Debug, Default)]
pub(super) struct Errors(Vec<(About, Reported)>);

impl Errors {
    pub(super) fn note(&mut self, about: About, reported: Reported) {
        self.over(about);
        self.0.push((about, reported));
    }

    /// [`Errors::note`] for something tried again and again: the same message
    /// is not a newer error.
    pub(super) fn still(&mut self, about: About, reported: Reported) {
        if self.about(about).map(|(_, message, _)| message) != Some(&reported.1) {
            self.note(about, reported);
        }
    }

    pub(super) fn over(&mut self, about: About) {
        self.0.retain(|(noted, _)| *noted != about);
    }

    pub(super) fn about(&self, about: About) -> Option<&Reported> {
        self.0
            .iter()
            .find_map(|(noted, reported)| (*noted == about).then_some(reported))
    }

    /// The one to show: the newest. Models that cannot be read are shown
    /// beside the error before them, which may be the reason.
    pub(super) fn shown(&self) -> Option<Reported> {
        let ((about, newest), earlier) = self.0.split_last()?;
        match earlier.last() {
            Some((_, (_, before, _)))
                if *about == About::Library && !before.contains(&newest.1) =>
            {
                let (code, message, time) = newest.clone();
                Some((code, format!("{before}; {message}"), time))
            }
            _ => Some(newest.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reported(message: &str) -> Reported {
        (None, message.into(), "2026-12-29T00:00:00Z".into())
    }

    #[test]
    fn an_error_ends_with_what_it_was_about_and_uncovers_the_one_before() {
        let mut errors = Errors::default();
        errors.note(About::Settings, reported("not saved"));
        errors.note(About::Connection, reported("unreachable"));
        errors.over(About::Enrolment);
        assert_eq!(errors.shown(), Some(reported("unreachable")));
        errors.note(About::Connection, reported("refused"));
        assert_eq!(errors.shown(), Some(reported("refused")));
        errors.still(About::Settings, reported("not saved"));
        assert_eq!(errors.shown(), Some(reported("refused")));
        errors.over(About::Connection);
        assert_eq!(errors.shown(), Some(reported("not saved")));
        errors.note(About::Library, reported("no library"));
        assert_eq!(errors.shown(), Some(reported("not saved; no library")));
        errors.over(About::Settings);
        assert_eq!(errors.shown(), Some(reported("no library")));
        errors.over(About::Library);
        assert_eq!(errors.shown(), None);
    }
}
