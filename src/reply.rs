use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, ErrorCode, ErrorData, JsonRpcError,
    JsonRpcResponse, JsonRpcVersion2_0, RequestId,
};
use serde::Serialize;

const OVER_BUDGET: &str = "Shorten request ID or raise output budget";

pub struct Budget {
    pub id: RequestId,
    pub bytes: usize,
    pub legacy: bool,
}

fn wire_bytes(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |data| data.len().saturating_add(1))
}

// The SDK can reject malformed calls before a handler sees them.
pub fn fit_error(frame: &mut JsonRpcError, bytes: usize) {
    if wire_bytes(frame) <= bytes {
        return;
    }
    let had_detail = frame.error.data.take().is_some();
    if had_detail && wire_bytes(frame) <= bytes {
        return;
    }
    let alternatives: &[&str] = match frame.error.code {
        ErrorCode::INVALID_PARAMS if had_detail => &["Check parameters", "Fix args", "Fix"],
        ErrorCode::METHOD_NOT_FOUND => &["Check tools/list", "tools/list", "List"],
        _ => &[OVER_BUDGET, "Raise budget", "Raise cap"],
    };
    for &message in alternatives {
        frame.error.message = message.into();
        if wire_bytes(frame) <= bytes {
            return;
        }
    }
    frame.error.message = "Raise budget".into();
}

impl Budget {
    // A partial search row loses its position. Measure whole rows, including
    // the continuation for the first row that did not fit.
    pub fn rows(
        &self,
        count: usize,
        first_provisional: Option<usize>,
        render: impl Fn(usize) -> String,
    ) -> Result<CallToolResponse, ErrorData> {
        let fit = |n| self.text(false, "", |_| render(n));
        if count <= 1 {
            return fit(count);
        }
        if let Ok(all) = fit(count) {
            return Ok(all);
        }
        // Omitting the first provisional row drops the verified continuation.
        // That prefix can fit even when a single row cannot.
        let mut lo = first_provisional
            .filter(|&n| n > 0 && n < count)
            .unwrap_or(1);
        let mut hi = count - 1;
        let mut best = match fit(lo) {
            Err(_) if lo > 1 => {
                hi = lo - 1;
                lo = 1;
                fit(1)?
            }
            result => result?,
        };
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if let Ok(result) = fit(mid) {
                best = result;
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        Ok(best)
    }

    // Engines keep coverage and recovery in the header. Only display may be cut.
    pub fn text(
        &self,
        is_error: bool,
        display: &str,
        header: impl Fn(usize) -> String,
    ) -> Result<CallToolResponse, ErrorData> {
        let render = |end| {
            let mut text = header(end);
            if end < display.len() {
                text.push_str("\ndelivery=clipped");
            }
            if end > 0 {
                text.push('\n');
                text.push_str(&display[..end]);
            }
            let content = vec![ContentBlock::text(text)];
            let mut result = if is_error {
                CallToolResult::error(content)
            } else {
                CallToolResult::success(content)
            };
            if self.legacy {
                result.result_type = None;
            }
            let frame = JsonRpcResponse {
                jsonrpc: JsonRpcVersion2_0,
                id: self.id.clone(),
                result,
            };
            (wire_bytes(&frame) <= self.bytes).then_some(frame.result)
        };

        if display.len() <= self.bytes
            && let Some(full) = render(display.len())
        {
            return Ok(full.into());
        }
        let mut best = render(0).ok_or_else(|| ErrorData::invalid_params(OVER_BUDGET, None))?;
        let (mut lo, mut hi) = (0, self.bytes.min(display.len()));
        while lo < hi {
            let probe = lo + (hi - lo).div_ceil(2);
            let mut mid = probe;
            while !display.is_char_boundary(mid) {
                mid += 1;
            }
            if mid <= hi
                && let Some(result) = render(mid)
            {
                best = result;
                lo = mid;
            } else {
                hi = probe - 1;
            }
        }
        if lo == 0 && !display.is_empty() && !is_error {
            return Err(ErrorData::invalid_params(OVER_BUDGET, None));
        }
        Ok(best.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_id_count_without_losing_status() {
        let display = "🙂\n\t\"\\\0".repeat(5000);
        for legacy in [false, true] {
            let budget = Budget {
                id: RequestId::String("路\n\"".repeat(10).into()),
                bytes: 4936,
                legacy,
            };
            let header = |n| format!("scope=complete observed=7 slice=complete next={n}");
            let CallToolResponse::Complete(result) = budget.text(false, &display, header).unwrap()
            else {
                panic!("expected a complete tool response");
            };
            assert_eq!(result.content.len(), 1);
            let json = serde_json::to_value(&result).unwrap();
            let text = json["content"][0]["text"].as_str().unwrap();
            let (status, shown) = text.split_once("\ndelivery=clipped\n").unwrap();
            assert_eq!(status, header(shown.len()));
            assert!(display.starts_with(shown));
            let frame = JsonRpcResponse {
                jsonrpc: JsonRpcVersion2_0,
                id: budget.id,
                result,
            };
            assert!((4931..=4936).contains(&wire_bytes(&frame)));
        }
    }

    #[test]
    fn required_status_must_fit_before_work() {
        let budget = Budget {
            id: RequestId::Number(1),
            bytes: 200,
            legacy: true,
        };
        let status = "applied backup=".to_owned() + &"x".repeat(200);
        assert!(budget.text(false, "", |_| status.clone()).is_err());
        let result = budget
            .text(false, &"diff".repeat(200), |_| "applied backup=123".into())
            .unwrap();
        let CallToolResponse::Complete(result) = result else {
            panic!("missing result")
        };
        let json = serde_json::to_value(result).unwrap();
        assert!(
            json["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("applied backup=123\ndelivery=clipped")
        );
    }
}
