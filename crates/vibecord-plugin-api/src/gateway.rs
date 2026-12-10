use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opcode(pub u8);

impl Opcode {
    pub const DISPATCH: Self = Self(0);
    pub const HEARTBEAT: Self = Self(1);
    pub const IDENTIFY: Self = Self(2);
    pub const PRESENCE_UPDATE: Self = Self(3);
    pub const VOICE_STATE_UPDATE: Self = Self(4);
    pub const RESUME: Self = Self(6);
    pub const REQUEST_GUILD_MEMBERS: Self = Self(8);
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dispatch {
    pub name: String,
    pub seq: Option<u64>,
    pub data: Value,
}

impl Dispatch {
    pub fn new(name: impl Into<String>, seq: Option<u64>, data: Value) -> Self {
        Self {
            name: name.into(),
            seq,
            data,
        }
    }

    pub fn is(&self, name: &str) -> bool {
        self.name == name
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GatewayCommand {
    pub op: Opcode,
    pub data: Value,
}
