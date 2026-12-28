use super::panel::clip;
use crate::PluginState;

const MAX_NAMED_MATCHES: usize = 10;
const QUERY_LIMIT: usize = 50;

pub enum Search<'a> {
    Found(&'a PluginState),
    Ambiguous(Vec<&'a PluginState>),
    Missing,
}

impl<'a> Search<'a> {
    pub fn of(plugins: &'a [PluginState], query: &str) -> Self {
        let wanted = query.to_lowercase();
        let exact = plugins
            .iter()
            .find(|state| state.meta.id == query)
            .or_else(|| {
                plugins
                    .iter()
                    .find(|state| state.meta.name.to_lowercase() == wanted)
            });

        if let Some(state) = exact {
            return Self::Found(state);
        }

        let partial: Vec<&PluginState> = plugins
            .iter()
            .filter(|state| {
                state.meta.id.to_lowercase().contains(&wanted)
                    || state.meta.name.to_lowercase().contains(&wanted)
            })
            .collect();

        match partial.as_slice() {
            [] => Self::Missing,
            [state] => Self::Found(state),
            _ => Self::Ambiguous(partial),
        }
    }

    pub fn notice(&self, query: &str) -> Option<String> {
        let query = clip(&query.replace('`', "ˋ"), QUERY_LIMIT);

        match self {
            Self::Found(_) => None,
            Self::Missing => Some(format!("Nothing matches `{query}`.")),

            Self::Ambiguous(matches) => {
                let names: Vec<&str> = matches
                    .iter()
                    .take(MAX_NAMED_MATCHES)
                    .map(|state| state.meta.name)
                    .collect();
                let rest = match matches.len() - names.len() {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };

                Some(format!(
                    "Several plugins match `{query}`: {}{rest}. Type more of the name.",
                    names.join(", ")
                ))
            }
        }
    }
}
