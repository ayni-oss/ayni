use ayni_core::{CatalogEntry, SignalKind};

/// Tool catalog for the Go adapter.
pub static GO_CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        name: "go",
        for_signals: &[
            SignalKind::Test,
            SignalKind::Coverage,
            SignalKind::Size,
            SignalKind::Deps,
        ],
        opt_in: false,
    },
    CatalogEntry {
        name: "gocyclo",
        for_signals: &[SignalKind::Complexity],
        opt_in: false,
    },
    CatalogEntry {
        name: "gremlins",
        for_signals: &[SignalKind::Mutation],
        opt_in: true,
    },
];

#[cfg(test)]
mod tests {
    use super::GO_CATALOG;
    use ayni_core::SignalKind;

    #[test]
    fn mutation_requires_opt_in() {
        assert!(GO_CATALOG.iter().any(|entry| entry.name == "gremlins"
            && entry.opt_in
            && entry.for_signals == [SignalKind::Mutation]));
    }
}
