//! Unary gRPC-Web over `fetch`: one protobuf message in, one out.
//!
//! A request body is one data frame: flag `0x00`, a 4-byte big-endian
//! length, the message. A response is data frames, then a trailer frame
//! (flag `0x80`) with `grpc-status` and `grpc-message` lines. A response
//! with no body ("trailers-only") carries the status in its headers.

use prost::Message;

/// A gRPC status that isn't OK, or a transport failure (code 14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The gRPC status code.
    pub code: u32,
    /// What went wrong.
    pub message: String,
}

impl Status {
    /// `UNAUTHENTICATED`: sign in again.
    pub const UNAUTHENTICATED: u32 = 16;
    /// `NOT_FOUND`.
    pub const NOT_FOUND: u32 = 5;
    /// `UNAVAILABLE`, also used for network failures.
    pub const UNAVAILABLE: u32 = 14;

    fn new(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.code {
            1 => "cancelled",
            3 => "invalid argument",
            4 => "deadline exceeded",
            5 => "not found",
            7 => "permission denied",
            8 => "resource exhausted",
            13 => "internal error",
            14 => "unavailable",
            16 => "not signed in",
            _ => "error",
        };
        if self.message.is_empty() {
            f.write_str(name)
        } else {
            write!(f, "{name}: {}", self.message)
        }
    }
}

/// Frames a message for the request body.
pub fn encode<M: Message>(msg: &M) -> Vec<u8> {
    let body = msg.encode_to_vec();
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(0);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend(body);
    out
}

use crate::router::hex;

/// Percent-decoding, as `grpc-message` uses.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The status in trailer lines (`name: value`, CRLF-separated), if any.
pub fn status_from_trailers(text: &str) -> Option<Status> {
    let mut code = None;
    let mut message = String::new();
    for line in text.split("\r\n").flat_map(|l| l.split('\n')) {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "grpc-status" => code = v.trim().parse().ok(),
            "grpc-message" => message = percent_decode(v.trim()),
            _ => {}
        }
    }
    code.map(|c| Status::new(c, message))
}

/// Parses a response body: the message, or the status that replaced it.
pub fn decode<M: Message + Default>(body: &[u8]) -> Result<M, Status> {
    let mut data: Option<&[u8]> = None;
    let mut status = None;
    let mut rest = body;
    while rest.len() >= 5 {
        let flag = rest[0];
        let len = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
        if rest.len() < 5 + len {
            return Err(Status::new(13, "truncated response frame"));
        }
        let payload = &rest[5..5 + len];
        if flag & 0x80 != 0 {
            status = status_from_trailers(&String::from_utf8_lossy(payload));
        } else if data.is_none() {
            data = Some(payload);
        }
        rest = &rest[5 + len..];
    }
    match status {
        Some(s) if s.code != 0 => Err(s),
        _ => match data {
            Some(d) => M::decode(d).map_err(|e| Status::new(13, format!("bad response: {e}"))),
            None => Err(Status::new(13, "empty response")),
        },
    }
}

#[cfg(target_arch = "wasm32")]
pub use browser::unary;

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::Uint8Array;
    use prost::Message;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestCredentials, RequestInit, Response};

    use super::{Status, decode, encode, status_from_trailers};

    fn net(e: impl std::fmt::Debug) -> Status {
        Status::new(Status::UNAVAILABLE, format!("network: {e:?}"))
    }

    /// Calls `/{service}/{method}` on this origin. `organisation`, when set,
    /// goes in `x-catalog-organisation`.
    pub async fn unary<Req: Message, Resp: Message + Default>(
        path: &str,
        req: &Req,
        organisation: Option<&str>,
    ) -> Result<Resp, Status> {
        let body = Uint8Array::from(encode(req).as_slice());
        let init = RequestInit::new();
        init.set_method("POST");
        init.set_credentials(RequestCredentials::SameOrigin);
        init.set_body(&body);
        let request = Request::new_with_str_and_init(path, &init).map_err(net)?;
        let h = request.headers();
        h.set("content-type", "application/grpc-web+proto")
            .map_err(net)?;
        h.set("accept", "application/grpc-web+proto").map_err(net)?;
        h.set("x-grpc-web", "1").map_err(net)?;
        if let Some(org) = organisation {
            h.set("x-catalog-organisation", org).map_err(net)?;
        }
        let window = web_sys::window().ok_or_else(|| net("no window"))?;
        let resp: Response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(net)?
            .dyn_into()
            .map_err(net)?;
        if !resp.ok() {
            return Err(Status::new(
                if resp.status() == 401 {
                    Status::UNAUTHENTICATED
                } else {
                    Status::UNAVAILABLE
                },
                format!("HTTP {}", resp.status()),
            ));
        }
        // Trailers-only responses carry the status in the headers.
        let headers = resp.headers();
        if let Ok(Some(code)) = headers.get("grpc-status")
            && code != "0"
        {
            let message = headers
                .get("grpc-message")
                .ok()
                .flatten()
                .unwrap_or_default();
            return Err(status_from_trailers(&format!(
                "grpc-status:{code}\r\ngrpc-message:{message}"
            ))
            .unwrap_or_else(|| Status::new(2, "bad status")));
        }
        let buf = JsFuture::from(resp.array_buffer().map_err(net)?)
            .await
            .map_err(net)?;
        decode(&Uint8Array::new(&buf).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use catalog_proto::v1::{GetResourceRequest, GetResourceResponse, Resource};

    fn frame(flag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![flag];
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn requests_are_one_data_frame() {
        let req = GetResourceRequest {
            r#ref: "component:checkout".into(),
        };
        let body = encode(&req);
        assert_eq!(body[0], 0);
        assert_eq!(&body[5..], req.encode_to_vec().as_slice());
        assert_eq!(
            u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize,
            body.len() - 5
        );
    }

    #[test]
    fn a_message_then_ok_trailers_decodes() {
        let msg = GetResourceResponse {
            resource: Some(Resource {
                r#ref: "team:payments".into(),
                ..Default::default()
            }),
        };
        let mut body = frame(0, &msg.encode_to_vec());
        body.extend(frame(0x80, b"grpc-status:0\r\ngrpc-message:\r\n"));
        let got: GetResourceResponse = decode(&body).unwrap();
        assert_eq!(got.resource.unwrap().r#ref, "team:payments");
    }

    #[test]
    fn error_trailers_become_a_status() {
        let body = frame(
            0x80,
            b"grpc-status: 5\r\ngrpc-message: no%20such%20resource\r\n",
        );
        let err = decode::<GetResourceResponse>(&body).unwrap_err();
        assert_eq!(err, Status::new(5, "no such resource"));
        assert_eq!(err.to_string(), "not found: no such resource");
    }

    #[test]
    fn truncated_frames_are_an_error() {
        let mut body = frame(0, b"abc");
        body.truncate(6);
        assert_eq!(decode::<GetResourceResponse>(&body).unwrap_err().code, 13);
    }
}
