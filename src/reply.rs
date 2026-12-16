use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, ErrorData, JsonRpcError, JsonRpcResponse,
    JsonRpcVersion2_0, RequestId,
};
use serde::Serialize;

#[derive(Clone)]
pub struct Budget {
    pub id: RequestId,
    pub bytes: usize,
    pub legacy: bool,
}

fn wire_bytes(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |data| data.len().saturating_add(1))
}

impl Budget {
    fn impossible(&self) -> ErrorData {
        let error = ErrorData::invalid_params("Shorten request ID or raise output budget", None);
        let frame = JsonRpcError::new(Some(self.id.clone()), error);
        if wire_bytes(&frame) <= self.bytes {
            frame.error
        } else {
            ErrorData::invalid_params("Raise budget", None)
        }
    }

    pub fn error(&self, error: ErrorData) -> ErrorData {
        let frame = JsonRpcError::new(Some(self.id.clone()), error);
        if wire_bytes(&frame) <= self.bytes {
            frame.error
        } else {
            self.impossible()
        }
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
        let mut best = render(0).ok_or_else(|| self.impossible())?;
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
