use serde::{Deserialize, Serialize};

/// The five exchange domains owned by `Alioth.Domain`: labor, container,
/// goods, place and finance. Wildcard and unknown remain input classifications,
/// not additional domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExchangeDomain {
    L,
    C,
    G,
    P,
    F,
}

impl ExchangeDomain {
    pub const ALL: [Self; 5] = [Self::L, Self::C, Self::G, Self::P, Self::F];

    pub const fn code(self) -> &'static str {
        match self {
            Self::L => "L",
            Self::C => "C",
            Self::G => "G",
            Self::P => "P",
            Self::F => "F",
        }
    }
}

/// A fail-closed coverage certificate for one loaded chain/status snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCoverageCertificate {
    pub covered: Vec<ExchangeDomain>,
    pub indeterminate: bool,
}

impl DomainCoverageCertificate {
    pub fn is_valid(&self) -> bool {
        !self.indeterminate
            && ExchangeDomain::ALL
                .iter()
                .all(|domain| self.covered.contains(domain))
    }

    pub fn covered_codes(&self) -> Vec<String> {
        ExchangeDomain::ALL
            .iter()
            .filter(|domain| self.covered.contains(domain))
            .map(|domain| domain.code().to_owned())
            .collect()
    }

    pub fn missing_codes(&self) -> Vec<String> {
        ExchangeDomain::ALL
            .iter()
            .filter(|domain| !self.covered.contains(domain))
            .map(|domain| domain.code().to_owned())
            .collect()
    }
}
