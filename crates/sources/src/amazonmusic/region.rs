const EP_NA: &str = "https://na.web.skill.music.a2z.com";
const EP_EU: &str = "https://eu.web.skill.music.a2z.com";
const EP_FE: &str = "https://fe.web.skill.music.a2z.com";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    Us,
    Mx,
    Br,
    Ca,
    Uk,
    De,
    Fr,
    It,
    Es,
    In,
    Sa,
    Ae,
    Jp,
    Au,
}

pub(crate) struct RegionInfo {
    pub domain: &'static str,
    pub skill_endpoint: &'static str,
    pub language: &'static str,
    pub currency: &'static str,
    pub feature_flags: &'static str,
}

impl Region {
    pub(crate) const FALLBACK_POOL: [Self; 3] = [Self::Us, Self::Uk, Self::Jp];

    const ALL: [Self; 14] = [
        Self::Us,
        Self::Mx,
        Self::Br,
        Self::Ca,
        Self::Uk,
        Self::De,
        Self::Fr,
        Self::It,
        Self::Es,
        Self::In,
        Self::Sa,
        Self::Ae,
        Self::Jp,
        Self::Au,
    ];

    pub(crate) const fn info(self) -> RegionInfo {
        match self {
            Self::Us => RegionInfo {
                domain: "music.amazon.com",
                skill_endpoint: EP_NA,
                language: "en_US",
                currency: "USD",
                feature_flags: "",
            },
            Self::Mx => RegionInfo {
                domain: "music.amazon.com.mx",
                skill_endpoint: EP_NA,
                language: "es_MX",
                currency: "MXN",
                feature_flags: "",
            },
            Self::Br => RegionInfo {
                domain: "music.amazon.com.br",
                skill_endpoint: EP_NA,
                language: "pt_BR",
                currency: "BRL",
                feature_flags: "",
            },
            Self::Ca => RegionInfo {
                domain: "music.amazon.ca",
                skill_endpoint: EP_NA,
                language: "en_CA",
                currency: "CAD",
                feature_flags: "",
            },
            Self::Uk => RegionInfo {
                domain: "music.amazon.co.uk",
                skill_endpoint: EP_EU,
                language: "en_GB",
                currency: "GBP",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::De => RegionInfo {
                domain: "music.amazon.de",
                skill_endpoint: EP_EU,
                language: "de_DE",
                currency: "EUR",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::Fr => RegionInfo {
                domain: "music.amazon.fr",
                skill_endpoint: EP_EU,
                language: "fr_FR",
                currency: "EUR",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::It => RegionInfo {
                domain: "music.amazon.it",
                skill_endpoint: EP_EU,
                language: "it_IT",
                currency: "EUR",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::Es => RegionInfo {
                domain: "music.amazon.es",
                skill_endpoint: EP_EU,
                language: "es_ES",
                currency: "EUR",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::In => RegionInfo {
                domain: "music.amazon.in",
                skill_endpoint: EP_EU,
                language: "en_IN",
                currency: "INR",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::Sa => RegionInfo {
                domain: "music.amazon.sa",
                skill_endpoint: EP_EU,
                language: "ar_SA",
                currency: "SAR",
                feature_flags: "",
            },
            Self::Ae => RegionInfo {
                domain: "music.amazon.ae",
                skill_endpoint: EP_EU,
                language: "ar_AE",
                currency: "AED",
                feature_flags: "",
            },
            Self::Jp => RegionInfo {
                domain: "music.amazon.co.jp",
                skill_endpoint: EP_FE,
                language: "ja_JP",
                currency: "JPY",
                feature_flags: "hd-supported,uhd-supported",
            },
            Self::Au => RegionInfo {
                domain: "music.amazon.com.au",
                skill_endpoint: EP_FE,
                language: "en_AU",
                currency: "AUD",
                feature_flags: "hd-supported,uhd-supported",
            },
        }
    }

    pub(crate) fn from_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
        let host = rest
            .split(['/', '?', '#'])
            .next()?
            .strip_prefix("www.")
            .unwrap_or_else(|| rest.split(['/', '?', '#']).next().unwrap_or(""));
        Self::ALL.into_iter().find(|r| r.info().domain.eq_ignore_ascii_case(host))
    }
}
