/// A parsed adapter response, with echo, `SEARCHING...` and blank lines removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// `OK`
    Ok,
    /// `NO DATA`: the vehicle didn't answer the request.
    NoData,
    /// `?`: the adapter didn't understand the command (e.g. `ST*` on a plain ELM327).
    Unknown,
    /// One of the adapter's error messages.
    Error(AdapterError),
    /// Anything else: identity strings, voltages, OBD data lines.
    Text(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    UnableToConnect,
    CanError,
    BusInit,
    BusBusy,
    BusError,
    BufferFull,
    DataError,
    RxError,
    FeedbackError,
    Stopped,
    LowVoltageReset,
    ActivityAlert,
    /// `ERRxx` internal error codes.
    Internal(String),
}

impl AdapterError {
    fn from_line(line: &str) -> Option<Self> {
        use AdapterError::*;
        Some(match line {
            "UNABLE TO CONNECT" => UnableToConnect,
            "CAN ERROR" => CanError,
            "BUS BUSY" => BusBusy,
            "BUS ERROR" => BusError,
            "BUFFER FULL" => BufferFull,
            "DATA ERROR" => DataError,
            "FB ERROR" => FeedbackError,
            "STOPPED" => Stopped,
            "LV RESET" => LowVoltageReset,
            "ACT ALERT" => ActivityAlert,
            l if l.starts_with("BUS INIT:") && l.contains("ERROR") => BusInit,
            l if l.ends_with("<DATA ERROR") => DataError,
            l if l.ends_with("<RX ERROR") => RxError,
            l if l.len() > 3
                && l.starts_with("ERR")
                && l[3..].chars().all(|c| c.is_ascii_digit()) =>
            {
                Internal(l[3..].to_string())
            }
            _ => return None,
        })
    }
}

impl Response {
    /// Parse the raw text the adapter sent before its `>` prompt in reply to `command`.
    pub fn parse(command: &str, raw: &str) -> Self {
        let mut lines: Vec<&str> = raw
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();

        // Echo is on until ATE0; drop it if present.
        if lines
            .first()
            .is_some_and(|l| l.eq_ignore_ascii_case(command.trim()))
        {
            lines.remove(0);
        }
        // Progress chatter, not part of the answer.
        let is_progress = |l: &&str| {
            l.starts_with("SEARCHING") || (l.starts_with("BUS INIT:") && l.ends_with("OK"))
        };
        lines.retain(|l| !is_progress(l));

        if let Some(err) = lines.iter().find_map(|l| AdapterError::from_line(l)) {
            return Response::Error(err);
        }
        match lines.as_slice() {
            ["OK"] => Response::Ok,
            ["?"] => Response::Unknown,
            ["NO DATA"] => Response::NoData,
            _ => Response::Text(lines.into_iter().map(String::from).collect()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_echo_and_detects_ok() {
        assert_eq!(Response::parse("ATE0", "ATE0\rOK\r\r"), Response::Ok);
    }

    #[test]
    fn unknown_command() {
        assert_eq!(Response::parse("STI", "?\r\r"), Response::Unknown);
    }

    #[test]
    fn searching_is_removed() {
        assert_eq!(
            Response::parse("0100", "SEARCHING...\r41 00 BE 3F A8 13\r\r"),
            Response::Text(vec!["41 00 BE 3F A8 13".into()])
        );
        assert_eq!(
            Response::parse("0100", "SEARCHING...\rNO DATA\r\r"),
            Response::NoData
        );
    }

    #[test]
    fn errors() {
        assert_eq!(
            Response::parse("0100", "SEARCHING...\rUNABLE TO CONNECT\r\r"),
            Response::Error(AdapterError::UnableToConnect)
        );
        assert_eq!(
            Response::parse("0100", "BUS INIT: ...ERROR\r\r"),
            Response::Error(AdapterError::BusInit)
        );
        assert_eq!(
            Response::parse("0100", "ERR94\r\r"),
            Response::Error(AdapterError::Internal("94".into()))
        );
    }

    #[test]
    fn multi_line_text() {
        assert_eq!(
            Response::parse(
                "0100",
                "7E8 06 41 00 BE 3F A8 13\r7E9 06 41 00 98 18 80 11\r\r"
            ),
            Response::Text(vec![
                "7E8 06 41 00 BE 3F A8 13".into(),
                "7E9 06 41 00 98 18 80 11".into()
            ])
        );
    }
}
