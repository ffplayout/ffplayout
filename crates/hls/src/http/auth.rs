use std::{
    collections::{BTreeMap, HashSet},
    env,
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    },
    sign::v4,
};
use reqwest::{
    Method, RequestBuilder, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};

/// Authentication settings containing environment variable names only.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HlsHttpAuth {
    Basic {
        username: String,
        password_env: String,
    },
    Bearer {
        token_env: String,
    },
    Headers {
        headers: BTreeMap<String, String>,
    },
    AwsSigv4 {
        region: String,
        #[serde(default = "s3_service")]
        service: String,
        access_key_id_env: String,
        secret_access_key_env: String,
        session_token_env: Option<String>,
    },
}

fn s3_service() -> String {
    "s3".into()
}

impl HlsHttpAuth {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Basic {
                username,
                password_env,
            } => {
                ensure!(
                    !username.trim().is_empty()
                        && !username.contains(':')
                        && !username.chars().any(char::is_control),
                    "invalid HLS HTTP Basic username"
                );
                validate_env(password_env)?;
            }
            Self::Bearer { token_env } => validate_env(token_env)?,
            Self::Headers { headers } => {
                ensure!(!headers.is_empty(), "HLS HTTP auth headers are empty");
                let mut names = HashSet::new();

                for (name, variable) in headers {
                    let name = HeaderName::from_bytes(name.as_bytes())
                        .context("invalid HLS HTTP auth header name")?;

                    ensure!(
                        !matches!(
                            name.as_str(),
                            "connection"
                                | "content-length"
                                | "content-type"
                                | "host"
                                | "proxy-authorization"
                                | "te"
                                | "trailer"
                                | "transfer-encoding"
                                | "upgrade"
                        ) && names.insert(name),
                        "reserved or duplicate HLS HTTP auth header name"
                    );
                    validate_env(variable)?;
                }
            }
            Self::AwsSigv4 {
                region,
                service,
                access_key_id_env,
                secret_access_key_env,
                session_token_env,
            } => {
                ensure!(
                    [region, service].into_iter().all(|value| !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
                    "invalid HLS HTTP AWS region or signing service"
                );
                validate_env(access_key_id_env)?;
                validate_env(secret_access_key_env)?;
                if let Some(variable) = session_token_env {
                    validate_env(variable)?;
                }
            }
        }

        Ok(())
    }

    pub(super) fn resolve(&self) -> Result<UploadAuth> {
        self.resolve_with(secret)
    }

    fn resolve_with(&self, read: impl Fn(&str) -> Result<String>) -> Result<UploadAuth> {
        self.validate()?;

        Ok(match self {
            Self::Basic {
                username,
                password_env,
            } => UploadAuth::Basic {
                username: username.clone(),
                password: read(password_env)?,
            },
            Self::Bearer { token_env } => {
                let mut headers = HeaderMap::new();
                let token = read(token_env)?;

                headers.insert(
                    "authorization",
                    sensitive_header(&format!("Bearer {token}"))?,
                );
                UploadAuth::Headers(headers)
            }
            Self::Headers { headers } => {
                let mut values = HeaderMap::new();

                for (name, variable) in headers {
                    values.insert(
                        HeaderName::from_bytes(name.as_bytes())?,
                        sensitive_header(&read(variable)?)?,
                    );
                }

                UploadAuth::Headers(values)
            }
            Self::AwsSigv4 {
                region,
                service,
                access_key_id_env,
                secret_access_key_env,
                session_token_env,
            } => UploadAuth::AwsSigv4 {
                credentials: Credentials::new(
                    read(access_key_id_env)?,
                    read(secret_access_key_env)?,
                    session_token_env.as_deref().map(read).transpose()?,
                    None,
                    "ffplayout environment",
                ),
                region: region.clone(),
                service: service.clone(),
            },
        })
    }
}

fn validate_env(name: &str) -> Result<()> {
    ensure!(
        name.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid HLS HTTP auth environment variable name"
    );

    Ok(())
}

fn secret(name: &str) -> Result<String> {
    let value = env::var(name).map_err(|_| {
        anyhow::anyhow!("HLS HTTP auth variable {name} is missing or invalid UTF-8")
    })?;

    ensure!(
        !value.trim().is_empty(),
        "empty HLS HTTP auth variable {name}"
    );

    Ok(value)
}

fn sensitive_header(value: &str) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(value).context("invalid HLS HTTP auth header value")?;

    header.set_sensitive(true);
    Ok(header)
}

pub(super) enum UploadAuth {
    Basic {
        username: String,
        password: String,
    },
    Headers(HeaderMap),
    AwsSigv4 {
        credentials: Credentials,
        region: String,
        service: String,
    },
}

impl UploadAuth {
    pub fn apply(
        &self,
        request: RequestBuilder,
        method: &Method,
        url: &Url,
        content_type: Option<&str>,
        body: &[u8],
        time: SystemTime,
    ) -> Result<RequestBuilder> {
        match self {
            Self::Basic { username, password } => Ok(request.basic_auth(username, Some(password))),
            Self::Headers(headers) => Ok(request.headers(headers.clone())),
            Self::AwsSigv4 {
                credentials,
                region,
                service,
            } => {
                let mut settings = SigningSettings::default();
                settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
                if service == "s3" {
                    settings.percent_encoding_mode = PercentEncodingMode::Single;
                    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
                }

                let identity = credentials.clone().into();
                let params = v4::SigningParams::builder()
                    .identity(&identity)
                    .region(region)
                    .name(service)
                    .time(time)
                    .settings(settings)
                    .build()?
                    .into();
                let signable = SignableRequest::new(
                    method.as_str(),
                    url.as_str(),
                    content_type
                        .into_iter()
                        .map(|value| ("content-type", value)),
                    SignableBody::Bytes(body),
                )?;
                let (instructions, _) = sign(signable, &params)?.into_parts();
                let mut headers = HeaderMap::new();

                for (name, value) in instructions.headers() {
                    headers.insert(
                        HeaderName::from_bytes(name.as_bytes())?,
                        sensitive_header(value)?,
                    );
                }

                Ok(request.headers(headers))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use reqwest::{Client, Request};

    use super::*;

    fn request(
        auth: &HlsHttpAuth,
        method: Method,
        read: impl Fn(&str) -> Result<String>,
    ) -> Request {
        let client = Client::new();
        let url = Url::parse("https://examplebucket.s3.amazonaws.com/live/stream_1.ts").unwrap();
        let time = UNIX_EPOCH + Duration::from_secs(1_369_353_600);
        let auth = auth.resolve_with(read).unwrap();
        let content_type = (method == Method::PUT).then_some("video/mp2t");
        let body = if method == Method::PUT {
            &b"Test HLS segment"[..]
        } else {
            &[]
        };
        let mut request = client.request(method.clone(), url.clone());

        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }

        auth.apply(request, &method, &url, content_type, body, time)
            .unwrap()
            .build()
            .unwrap()
    }

    #[test]
    fn resolves_and_redacts_basic_bearer_and_custom_headers() {
        let basic = HlsHttpAuth::Basic {
            username: "uploader".into(),
            password_env: "PASSWORD".into(),
        };
        let bearer = HlsHttpAuth::Bearer {
            token_env: "TOKEN".into(),
        };
        let headers = HlsHttpAuth::Headers {
            headers: BTreeMap::from([
                ("AccessKey".into(), "KEY".into()),
                ("X-Upload-Id".into(), "ID".into()),
            ]),
        };

        let read = |name: &str| Ok(name.to_ascii_lowercase());
        let basic = request(&basic, Method::GET, read);
        let bearer = request(&bearer, Method::GET, read);
        let custom = request(&headers, Method::GET, read);

        assert_eq!(
            basic.headers()["authorization"],
            "Basic dXBsb2FkZXI6cGFzc3dvcmQ="
        );
        assert_eq!(bearer.headers()["authorization"], "Bearer token");
        assert_eq!(custom.headers()["accesskey"], "key");
        assert_eq!(custom.headers()["x-upload-id"], "id");
        assert!(basic.headers()["authorization"].is_sensitive());
        assert!(bearer.headers()["authorization"].is_sensitive());
        assert!(custom.headers()["accesskey"].is_sensitive());
    }

    #[test]
    fn signs_s3_put_and_get_with_the_correct_method_payload_and_session_token() {
        let auth = HlsHttpAuth::AwsSigv4 {
            region: "us-east-1".into(),
            service: "s3".into(),
            access_key_id_env: "ACCESS".into(),
            secret_access_key_env: "SECRET".into(),
            session_token_env: Some("TOKEN".into()),
        };
        let read = |name: &str| {
            Ok(match name {
                "ACCESS" => "AKIDEXAMPLE",
                "SECRET" => "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "TOKEN" => "token",
                _ => panic!("unexpected variable {name}"),
            }
            .into())
        };
        let put = request(&auth, Method::PUT, read);
        let headers = put.headers();

        assert_eq!(headers["x-amz-date"], "20130524T000000Z");
        assert_eq!(headers["x-amz-security-token"], "token");
        assert!(headers["x-amz-security-token"].is_sensitive());
        assert_eq!(
            headers["x-amz-content-sha256"],
            "660abfacc9d8785629a20cfd0c7b6d74c926daeaca66e781898b63acb6a8cb8e"
        );
        let get = request(&auth, Method::GET, read);
        let headers = get.headers();

        assert_eq!(headers["x-amz-security-token"], "token");
        assert_eq!(
            headers["x-amz-content-sha256"],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            headers["authorization"],
            concat!(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20130524/us-east-1/s3/aws4_request, ",
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, ",
                "Signature=8d0830b8b2793610c7497637afe3562f5cdfd53a1e820a3554c812218d3582b4"
            )
        );
        assert_eq!(
            put.headers()["authorization"],
            concat!(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20130524/us-east-1/s3/aws4_request, ",
                "SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token, ",
                "Signature=c68146be41fd08c69fa87805bf0fca822e510031305100c6e31b6f44ee503606"
            )
        );
    }

    #[test]
    fn rejects_routing_headers_and_invalid_secret_references() {
        for headers in [
            BTreeMap::from([("Host".into(), "HOST".into())]),
            BTreeMap::from([
                ("AccessKey".into(), "FIRST".into()),
                ("accesskey".into(), "SECOND".into()),
            ]),
            BTreeMap::from([("AccessKey".into(), "invalid=key".into())]),
        ] {
            assert!(HlsHttpAuth::Headers { headers }.validate().is_err());
        }

        let auth = HlsHttpAuth::Bearer {
            token_env: "TOKEN".into(),
        };

        assert!(auth.resolve_with(|_| Ok("one\r\ntwo".into())).is_err());
        assert!(
            auth.resolve_with(|_| anyhow::bail!("missing token"))
                .is_err()
        );
    }
}
