use serde::{Deserialize, Serialize};

pub const MAX_DROP_RESPONSE_BYTES: usize = 16 * 1024;
pub const MAX_DROP_PAGE: usize = 20;
pub const DROP_TOKEN_SECRET: &str = "diagnostic-drop-token";
pub const DROP_IDENTITY_SECRET: &str = "diagnostic-drop-identity";

#[derive(Debug, Serialize, Deserialize)]
pub struct DropReceipt {
    pub report_code: ReportCode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReportCode(String);

impl ReportCode {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ReportCode {
    type Error = &'static str;

    fn try_from(code: String) -> Result<Self, Self::Error> {
        if code.len() == 9
            && code.bytes().enumerate().all(|(i, b)| {
                if i == 4 {
                    b == b'-'
                } else {
                    b.is_ascii_uppercase() || b.is_ascii_digit()
                }
            })
        {
            Ok(Self(code))
        } else {
            Err("Invalid diagnostic report code")
        }
    }
}

impl From<ReportCode> for String {
    fn from(code: ReportCode) -> Self {
        code.0
    }
}

#[derive(Serialize, Deserialize)]
pub struct DropListing {
    pub reports: Vec<DropEntry>,
}

#[derive(Serialize, Deserialize)]
pub struct DropEntry {
    pub cursor: i64,
    pub report_code: ReportCode,
}
