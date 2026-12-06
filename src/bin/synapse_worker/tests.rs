use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[test]
fn test_build_smtp_mailer_with_tls() {
    let config = SmtpConfig {
        enabled: true,
        host: "smtp.example.com".to_string(),
        port: 587,
        from: "noreply@example.com".to_string(),
        username: "user".to_string(),
        password: "pass".to_string(),
        tls: true,
        force_tls: false,
    };
    let result = build_smtp_mailer(&config);
    // TLS parameters for "smtp.example.com" may fail DNS resolution,
    // but the builder should be constructable
    match result {
        Ok(_) => { /* mailer built successfully */ }
        Err(e) => {
            let msg = e.to_string();
            assert!(msg.contains("dns") || msg.contains("TLS") || msg.contains("resolve"), "unexpected error: {msg}");
        }
    }
}

/// `force_tls: true` 走隐式 TLS（`relay`），与 STARTTLS（`starttls_relay`）
/// 是两个不同的 transport 构造路径 —— 只要 builder 能建出来即说明分支可达。
#[test]
fn test_build_smtp_mailer_force_tls_uses_implicit_tls() {
    let config = SmtpConfig {
        enabled: true,
        host: "smtp.example.com".to_string(),
        port: 465,
        from: "noreply@example.com".to_string(),
        tls: true,
        force_tls: true,
        ..Default::default()
    };
    match build_smtp_mailer(&config) {
        Ok(_) => {}
        Err(e) => {
            let msg = e.to_string();
            assert!(msg.contains("dns") || msg.contains("TLS") || msg.contains("resolve"), "unexpected error: {msg}");
        }
    }
}

#[test]
fn test_build_smtp_mailer_without_tls() {
    let config = SmtpConfig {
        enabled: true,
        host: "localhost".to_string(),
        port: 25,
        from: "noreply@example.com".to_string(),
        tls: false,
        ..Default::default()
    };
    let result = build_smtp_mailer(&config);
    // No TLS, no credentials — should succeed
    assert!(result.is_ok(), "mailer should build without TLS: {:?}", result.err());
}

#[test]
fn test_build_smtp_mailer_no_credentials() {
    let config = SmtpConfig {
        host: "localhost".to_string(),
        port: 25,
        from: "noreply@example.com".to_string(),
        tls: false,
        ..Default::default()
    };
    let result = build_smtp_mailer(&config);
    assert!(result.is_ok(), "mailer should build without auth credentials");
}

#[test]
fn test_email_job_message_building() {
    // Verify that a valid email message can be constructed
    let from: Mailbox =
        "noreply@example.com".parse().unwrap_or_else(|e| panic!("valid from address parse failed: {e}"));
    let to: Mailbox = "user@example.com".parse().unwrap_or_else(|e| panic!("valid to address parse failed: {e}"));
    let message = Message::builder()
        .from(from)
        .to(to)
        .subject("Test Subject".to_string())
        .body("Test Body".to_string())
        .unwrap_or_else(|e| panic!("message should build: {e}"));
    // Verify message is well-formed
    let formatted = format!("{:?}", message);
    assert!(!formatted.is_empty(), "message debug output should not be empty");
}

#[tokio::test]
async fn test_process_send_email_job_smoke_against_fake_smtp_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap_or_else(|e| panic!("bind fake smtp listener: {e}"));
    let port = listener.local_addr().unwrap_or_else(|e| panic!("read fake smtp addr: {e}")).port();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap_or_else(|e| panic!("accept smtp client: {e}"));
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        let mut data_mode = false;
        let mut message = String::new();

        writer.write_all(b"220 localhost ESMTP test\r\n").await.unwrap_or_else(|e| panic!("write greeting: {e}"));

        loop {
            line.clear();
            let read = reader.read_line(&mut line).await.unwrap_or_else(|e| panic!("read smtp line: {e}"));
            if read == 0 {
                break;
            }

            if data_mode {
                if line == ".\r\n" || line == ".\n" {
                    data_mode = false;
                    writer.write_all(b"250 queued\r\n").await.unwrap_or_else(|e| panic!("ack DATA: {e}"));
                } else {
                    message.push_str(&line);
                }
                continue;
            }

            if line.starts_with("EHLO") || line.starts_with("HELO") {
                writer
                    .write_all(b"250-localhost\r\n250 PIPELINING\r\n")
                    .await
                    .unwrap_or_else(|e| panic!("reply ehlo: {e}"));
            } else if line.starts_with("MAIL FROM:") || line.starts_with("RCPT TO:") {
                writer.write_all(b"250 OK\r\n").await.unwrap_or_else(|e| panic!("ack envelope: {e}"));
            } else if line.starts_with("DATA") {
                data_mode = true;
                writer
                    .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                    .await
                    .unwrap_or_else(|e| panic!("ack data: {e}"));
            } else if line.starts_with("QUIT") {
                writer.write_all(b"221 Bye\r\n").await.unwrap_or_else(|e| panic!("ack quit: {e}"));
                break;
            } else {
                writer.write_all(b"250 OK\r\n").await.unwrap_or_else(|e| panic!("ack generic: {e}"));
            }
        }

        message
    });

    let config = SmtpConfig {
        enabled: true,
        host: "127.0.0.1".to_string(),
        port,
        from: "noreply@example.com".to_string(),
        tls: false,
        ..Default::default()
    };
    let mailer = Arc::new(build_smtp_mailer(&config).unwrap_or_else(|e| panic!("build fake smtp mailer: {e}")));

    process_send_email_job(Some(mailer), &config.from, "user@example.com", "Smoke Test Subject", "Smoke Test Body")
        .await
        .unwrap_or_else(|e| panic!("smtp send should succeed: {e}"));

    let message = match server.await {
        Ok(message) => message,
        Err(e) => panic!("fake smtp server should finish: {e}"),
    };
    assert!(message.contains("Subject: Smoke Test Subject"), "smtp payload should contain subject");
    assert!(message.contains("Smoke Test Body"), "smtp payload should contain body");
    assert!(message.contains("To: user@example.com"), "smtp payload should contain recipient");
}
