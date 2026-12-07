//! UI strings for the renderer (English and Czech).

use rpai_proto::AssistantState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Cs,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("cs") {
            Self::Cs
        } else {
            Self::En
        }
    }

    pub fn state(self, state: AssistantState) -> &'static str {
        use AssistantState::*;
        match (self, state) {
            (Self::En, Idle) => "idle",
            (Self::En, Thinking) => "thinking",
            (Self::En, Tool) => "working",
            (Self::En, Speaking) => "speaking",
            (Self::En, Error) => "error",
            (Self::En, Queued) => "queued",
            (Self::En, Paused) => "cooling",
            (Self::Cs, Idle) => "nečinný",
            (Self::Cs, Thinking) => "přemýšlí",
            (Self::Cs, Tool) => "pracuje",
            (Self::Cs, Speaking) => "mluví",
            (Self::Cs, Error) => "chyba",
            (Self::Cs, Queued) => "ve frontě",
            (Self::Cs, Paused) => "chladí se",
        }
    }

    pub fn neurons(self) -> &'static str {
        match self {
            Self::En => "neurons",
            Self::Cs => "neurony",
        }
    }

    pub fn synapses(self) -> &'static str {
        match self {
            Self::En => "synapses",
            Self::Cs => "synapse",
        }
    }

    pub fn fibers(self) -> &'static str {
        match self {
            Self::En => "fibers",
            Self::Cs => "vlákna",
        }
    }

    pub fn categories(self) -> &'static [&'static str; 6] {
        match self {
            Self::En => &crate::category::NAMES,
            Self::Cs => &crate::category::NAMES_CS,
        }
    }

    pub fn connecting(self) -> &'static str {
        match self {
            Self::En => "connecting to the server...",
            Self::Cs => "připojuji se k serveru...",
        }
    }
}
