//! 真实 mTLS MQTT 5 传输（基于 `rumqttc` v5 + `rustls`），以及对上层暴露的最小连接抽象。
//!
//! 上层 [`crate::adapter`] 只依赖 [`ConnectionFactory`] / [`MqttSink`] / [`Connection`]，
//! 因此单元测试可以注入内存假连接，而生产路径固定走 [`MtlsFactory`]（真实 TLS 握手 + MQTT 5）。
//!
//! 安全说明：
//! - 使用 rustls + ring，纯 Rust，无 OpenSSL/系统库依赖；
//! - 客户端证书校验服务端证书链（信任根为配置的 Mijia CA PEM），**不校验主机名**——
//!   中枢按局域网 IP 连接，而云端签发的服务端证书 CN/SAN 通常不是该 IP（`// UNVERIFIED:`）；
//! - 证书/私钥内容不会出现在日志或 Debug 输出中。

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rumqttc::v5::mqttbytes::v5::{ConnAck, ConnectReturnCode, Packet};
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::{AsyncClient, Event, EventLoop, MqttOptions};
use rumqttc::Transport;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::error::MipsError;

/// 入站消息：`(topic, payload)`。
pub(crate) type IncomingMessage = (String, Vec<u8>);

/// MQTT 5 连接的最小发布/订阅能力。
///
/// 约定：所有 publish/subscribe 使用 QoS 2（`ExactlyOnce`）。
#[async_trait]
pub(crate) trait MqttSink: Send + Sync {
    /// 以 QoS 2 发布一条消息；返回时消息已进入客户端发送队列（不代表对端已确认）。
    async fn publish(&self, topic: &str, payload: Vec<u8>) -> Result<(), MipsError>;
    /// 以 QoS 2 订阅主题过滤器。
    async fn subscribe(&self, topic: &str) -> Result<(), MipsError>;
    /// 发送 DISCONNECT（尽力而为）。
    async fn disconnect(&self);
}

/// 一条已建立的连接：发送端 + 入站消息流。
///
/// 当底层连接断开时，`inbound` 会被关闭（`recv()` 返回 `None`），上层据此触发重连。
pub(crate) struct Connection {
    pub(crate) sink: Arc<dyn MqttSink>,
    pub(crate) inbound: mpsc::Receiver<IncomingMessage>,
    /// 驱动任务在 `Connection` 被 drop 时自动中止。
    _driver: AbortOnDrop,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 建立连接并完成 MQTT 5 CONNECT/CONNACK 的工厂。
#[async_trait]
pub(crate) trait ConnectionFactory: Send + Sync {
    async fn connect(&self) -> Result<Connection, MipsError>;
}

/// 客户端证书校验器：校链（信任根 = 配置的 CA），**不校主机名**。
#[derive(Debug)]
struct NoHostnameVerify {
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for NoHostnameVerify {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let cert = rustls::server::ParsedCertificate::try_from(end_entity)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &cert,
            &self.roots,
            intermediates,
            now,
            self.provider.signature_verification_algorithms.all,
        )
        .map_err(|e| rustls::Error::General(format!("server certificate chain rejected: {e}")))?;
        // 注意：这里刻意不调用 verify_server_name —— 按局域网 IP 连接，不校主机名。
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// rustls CryptoProvider（ring 后端）。显式传给 `builder_with_provider`，不依赖进程级全局安装。
///
/// `rustls 0.23.49` 把 `ring::default_provider()` 标为 deprecated（提示缺后量子算法），
/// 但未提供等价的非弃用构造函数；本 crate 只用 ring，故在此处集中屏蔽该告警。
#[allow(deprecated)]
pub(crate) fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn parse_certs(pem: &str, what: &str) -> Result<Vec<CertificateDer<'static>>, MipsError> {
    let mut reader = pem.as_bytes();
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| MipsError::Credentials(format!("{what}: invalid PEM: {e}")))?;
    if certs.is_empty() {
        return Err(MipsError::Credentials(format!(
            "{what}: no CERTIFICATE block found in PEM"
        )));
    }
    Ok(certs)
}

fn parse_private_key(pem: &str, what: &str) -> Result<PrivateKeyDer<'static>, MipsError> {
    let mut reader = pem.as_bytes();
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| MipsError::Credentials(format!("{what}: invalid PEM: {e}")))?;
    key.ok_or_else(|| {
        MipsError::Credentials(format!(
            "{what}: no PRIVATE KEY block found in PEM (expected PKCS#8 / PKCS#1 / SEC1)"
        ))
    })
}

/// 用 CA PEM、客户端证书 PEM、客户端私钥 PEM 构造 rustls 客户端配置。
///
/// 错误信息只描述 PEM 结构问题，绝不包含私钥/证书内容。
pub(crate) fn build_client_tls(
    ca_pem: &str,
    client_cert_pem: &str,
    client_key_pem: &str,
) -> Result<Arc<ClientConfig>, MipsError> {
    let provider = crypto_provider();

    let ca_certs = parse_certs(ca_pem, "ca_pem")?;
    let mut roots = RootCertStore::empty();
    let (added, ignored) = roots.add_parsable_certificates(ca_certs);
    // 官方 CA bundle 通常同时包含签发 CA 与根 CA；rustls 只把其中可作为信任锚的证书计入 added，
    // 其余条目会被忽略（ignored）。只要至少有一个可用锚点即可，不能因 bundle 含多张证书而报错。
    if added == 0 {
        return Err(MipsError::Credentials(format!(
            "ca_pem: expected at least one valid CA certificate (added={added}, rejected={ignored})"
        )));
    }

    let client_certs = parse_certs(client_cert_pem, "client_cert_pem")?;
    let client_key = parse_private_key(client_key_pem, "client_key_pem")?;

    let verifier = Arc::new(NoHostnameVerify {
        roots: Arc::new(roots),
        provider: provider.clone(),
    });

    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| MipsError::Credentials(format!("TLS provider error: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(client_certs, client_key)
        .map_err(|e| {
            MipsError::Credentials(format!("client certificate/key rejected by rustls: {e}"))
        })?;
    Ok(Arc::new(config))
}

/// 生产路径：真实 mTLS MQTT 5 连接工厂。
pub(crate) struct MtlsFactory {
    host: String,
    port: u16,
    client_id: String,
    tls: Arc<ClientConfig>,
    keep_alive: Duration,
    connect_timeout: Duration,
    inbound_capacity: usize,
}

impl fmt::Debug for MtlsFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 不打印 tls 内部（可能间接包含私钥材料）
        f.debug_struct("MtlsFactory")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("client_id", &self.client_id)
            .field("keep_alive", &self.keep_alive)
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}

impl MtlsFactory {
    /// `host` 为中枢局域网 IP 字符串；`client_id` 为客户端自己的 virtual_did。
    pub(crate) fn new(
        host: &str,
        port: u16,
        client_id: &str,
        ca_pem: &str,
        client_cert_pem: &str,
        client_key_pem: &str,
    ) -> Result<Self, MipsError> {
        if client_id.is_empty() {
            return Err(MipsError::Credentials(
                "virtual_did (MQTT client id) is empty".into(),
            ));
        }
        if port == 0 {
            return Err(MipsError::Credentials("hub port must not be 0".into()));
        }
        let tls = build_client_tls(ca_pem, client_cert_pem, client_key_pem)?;
        Ok(Self {
            host: host.to_string(),
            port,
            client_id: client_id.to_string(),
            tls,
            // UNVERIFIED: keepalive 60s 来自协议资料；请求超时由上层控制。
            keep_alive: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10),
            inbound_capacity: 256,
        })
    }
}

/// 驱动 rumqttc `EventLoop`：首个 CONNACK 通过 `ready` 通知；之后把 PUBLISH 转发到入站通道。
async fn run_driver(
    mut eventloop: EventLoop,
    inbound: mpsc::Sender<IncomingMessage>,
    ready: oneshot::Sender<Result<(), MipsError>>,
) {
    let mut ready = Some(ready);
    let mut acked = false;
    loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(ConnAck { code, .. }))) => {
                if !acked {
                    acked = true;
                    if code == ConnectReturnCode::Success {
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(Ok(()));
                        }
                    } else {
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(Err(MipsError::Transport(format!(
                                "MQTT CONNACK refused: {code:?}"
                            ))));
                        }
                        return;
                    }
                }
            }
            Ok(Event::Incoming(Packet::Publish(p))) => {
                let topic = match String::from_utf8(p.topic.to_vec()) {
                    Ok(t) => t,
                    Err(_) => {
                        tracing::warn!("dropping inbound PUBLISH with non-UTF-8 topic");
                        continue;
                    }
                };
                if inbound.send((topic, p.payload.to_vec())).await.is_err() {
                    // 上层已不再接收：结束驱动。
                    return;
                }
            }
            Ok(_) => {}
            Err(e) => {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Err(MipsError::Transport(format!(
                        "MQTT connect failed: {e}"
                    ))));
                } else {
                    tracing::debug!(error = %e, "MQTT event loop ended");
                }
                return;
            }
        }
    }
}

struct RumqttSink {
    client: AsyncClient,
}

#[async_trait]
impl MqttSink for RumqttSink {
    async fn publish(&self, topic: &str, payload: Vec<u8>) -> Result<(), MipsError> {
        self.client
            .publish(topic.to_string(), QoS::ExactlyOnce, false, payload)
            .await
            .map_err(|e| MipsError::Transport(format!("MQTT publish to {topic} failed: {e}")))
    }

    async fn subscribe(&self, topic: &str) -> Result<(), MipsError> {
        self.client
            .subscribe(topic.to_string(), QoS::ExactlyOnce)
            .await
            .map_err(|e| MipsError::Transport(format!("MQTT subscribe to {topic} failed: {e}")))
    }

    async fn disconnect(&self) {
        let _ = self.client.disconnect().await;
    }
}

#[async_trait]
impl ConnectionFactory for MtlsFactory {
    async fn connect(&self) -> Result<Connection, MipsError> {
        let mut options = MqttOptions::new(self.client_id.clone(), self.host.clone(), self.port);
        options
            .set_transport(Transport::tls_with_config(
                rumqttc::TlsConfiguration::Rustls(self.tls.clone()),
            ))
            .set_keep_alive(self.keep_alive)
            .set_clean_start(true)
            .set_connection_timeout(self.connect_timeout.as_secs().max(1))
            // 入站帧上限：MIPS 帧最大 4 MiB，MQTT 包留一点余量。
            .set_max_packet_size(Some(
                (crate::frame::MAX_FRAME_LEN as u32).saturating_add(64 * 1024),
            ));

        let (client, eventloop) = AsyncClient::new(options, 64);
        let (inbound_tx, inbound_rx) = mpsc::channel(self.inbound_capacity);
        let (ready_tx, ready_rx) = oneshot::channel();
        let driver = tokio::spawn(run_driver(eventloop, inbound_tx, ready_tx));

        // 连接 + TLS 握手 + CONNACK 的总超时。
        let ready =
            match tokio::time::timeout(self.connect_timeout + Duration::from_secs(1), ready_rx)
                .await
            {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(MipsError::Transport(
                    "MQTT driver stopped before CONNACK".to_string(),
                )),
                Err(_) => Err(MipsError::Timeout(format!(
                    "MQTT connect to {}:{} timed out",
                    self.host, self.port
                ))),
            };
        match ready {
            Ok(()) => Ok(Connection {
                sink: Arc::new(RumqttSink { client }),
                inbound: inbound_rx,
                _driver: AbortOnDrop(driver),
            }),
            Err(e) => {
                driver.abort();
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_builder_rejects_bad_or_empty_pem_without_leaking_content() {
        let secret =
            "-----BEGIN PRIVATE KEY-----\nTOPSECRETSECRETSECRET\n-----END PRIVATE KEY-----\n";
        let err = build_client_tls("not a pem", "also not a pem", secret).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, MipsError::Credentials(_)), "{err:?}");
        assert!(
            !msg.contains("TOPSECRET"),
            "error leaked key material: {msg}"
        );

        let err = build_client_tls("", "", "").unwrap_err();
        assert!(matches!(err, MipsError::Credentials(_)));
    }

    #[test]
    fn factory_rejects_empty_client_id_and_zero_port() {
        // 仅验证参数校验发生在解析证书之前
        assert!(matches!(
            MtlsFactory::new("127.0.0.1", 8883, "", "x", "y", "z"),
            Err(MipsError::Credentials(_))
        ));
        assert!(matches!(
            MtlsFactory::new("127.0.0.1", 0, "123", "x", "y", "z"),
            Err(MipsError::Credentials(_))
        ));
    }
}
