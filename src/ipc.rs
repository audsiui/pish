use anyhow::{Context, Result, bail};
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, Name, ToFsName, ToNsName,
    tokio::{Stream, prelude::*},
};
use serde_json::Value;
use std::hash::{Hash, Hasher};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines, ReadHalf, WriteHalf};

use crate::paths::PishPaths;
use crate::protocol::WireMsg;

pub fn socket_name(paths: &PishPaths) -> Result<Name<'static>> {
    if GenericNamespaced::is_supported() {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        paths.home.hash(&mut hasher);
        let name = format!("pish-{:016x}", hasher.finish());
        Ok(name.to_ns_name::<GenericNamespaced>()?.into_owned())
    } else {
        Ok(paths
            .socket
            .clone()
            .to_fs_name::<GenericFilePath>()?
            .into_owned())
    }
}

pub struct IpcClient {
    /// `Lines` owns the partial-line buffer, so cancelling a read future
    /// (e.g. via `select!`) cannot drop bytes that were already consumed.
    reader: Lines<BufReader<ReadHalf<Stream>>>,
    writer: WriteHalf<Stream>,
    next_id: u64,
}

impl IpcClient {
    pub async fn connect(paths: &PishPaths) -> Result<Self> {
        let name = socket_name(paths)?;
        let stream = Stream::connect(name)
            .await
            .context("连接 pish daemon 失败，请先运行 `pish daemon`")?;
        let (read, write) = tokio::io::split(stream);
        #[allow(unused_mut)]
        let mut client = Self {
            reader: BufReader::new(read).lines(),
            writer: write,
            next_id: 1,
        };
        #[cfg(windows)]
        {
            let token = std::fs::read_to_string(paths.ipc_token()).with_context(|| {
                format!(
                    "读取 IPC token 失败（{}）；daemon 未运行或 token 缺失",
                    paths.ipc_token().display()
                )
            })?;
            client
                .call(
                    "runtime.authenticate",
                    serde_json::json!({"token": token.trim()}),
                )
                .await
                .context("IPC 认证失败")?;
        }
        Ok(client)
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&WireMsg::Request {
            id,
            method: method.to_string(),
            params,
        })
        .await?;

        match self.recv().await? {
            WireMsg::Response { id: rid, result } if rid == id => Ok(result),
            WireMsg::Error {
                id: rid,
                code,
                message,
            } if rid == id => bail!("daemon 返回错误 [{code}]: {message}"),
            other => bail!("意外的 daemon 消息: {other:?}"),
        }
    }

    async fn send(&mut self, msg: &WireMsg) -> Result<()> {
        let mut bytes = serde_json::to_vec(msg)?;
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await?;
        self.writer.flush().await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<WireMsg> {
        let line = self
            .reader
            .next_line()
            .await?
            .context("daemon 已断开连接")?;
        serde_json::from_str(&line).context("解析 daemon 消息失败")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use interprocess::local_socket::ListenerOptions;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    fn test_paths(home: &std::path::Path) -> PishPaths {
        PishPaths {
            home: home.to_path_buf(),
            config: home.join("config.json"),
            db: home.join("state.db"),
            lock: home.join("pish.lock"),
            socket: home.join("pish.sock"),
            logs: home.join("logs"),
            memories: home.join("memories"),
            skills: home.join("skills"),
            attachments: home.join("attachments"),
        }
    }

    /// A read cancelled mid-line must resume where it left off. `Lines` keeps
    /// the partial buffer, so cancelling `recv()` (as a `select!` arm does)
    /// must not lose bytes or desync the stream.
    #[tokio::test]
    async fn cancelled_read_keeps_partial_line() {
        let home = std::env::temp_dir().join(format!("pish-ipc-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let paths = test_paths(&home);
        #[cfg(windows)]
        std::fs::write(paths.ipc_token(), "test-token").unwrap();

        let listener = ListenerOptions::new()
            .name(socket_name(&paths).unwrap())
            .try_overwrite(true)
            .create_tokio()
            .unwrap();

        let daemon = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let (read, mut write) = tokio::io::split(stream);
            let mut read = BufReader::new(read);

            #[cfg(windows)]
            {
                let mut line = String::new();
                read.read_line(&mut line).await.unwrap();
                let (id, method) = match serde_json::from_str::<WireMsg>(&line).unwrap() {
                    WireMsg::Request { id, method, .. } => (id, method),
                    other => panic!("expected request, got {other:?}"),
                };
                assert_eq!(method, "runtime.authenticate");
                let mut bytes = serde_json::to_vec(&WireMsg::Response {
                    id,
                    result: json!({"ok": true}),
                })
                .unwrap();
                bytes.push(b'\n');
                write.write_all(&bytes).await.unwrap();
                write.flush().await.unwrap();
            }

            let mut line = String::new();
            read.read_line(&mut line).await.unwrap();
            let (id, method) = match serde_json::from_str::<WireMsg>(&line).unwrap() {
                WireMsg::Request { id, method, .. } => (id, method),
                other => panic!("expected request, got {other:?}"),
            };
            assert_eq!(method, "ping");

            // One response split across two writes. The gap is long enough for
            // the client to be cancelled after consuming the first half.
            let response = serde_json::to_string(&WireMsg::Response {
                id,
                result: json!({"pong": "hello"}),
            })
            .unwrap();
            let (head, tail) = response.split_at(response.len() / 2);
            write.write_all(head.as_bytes()).await.unwrap();
            write.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            write.write_all(tail.as_bytes()).await.unwrap();
            write.write_all(b"\n").await.unwrap();
            write.flush().await.unwrap();

            let mut line = String::new();
            read.read_line(&mut line).await.unwrap();
            let (id, method) = match serde_json::from_str::<WireMsg>(&line).unwrap() {
                WireMsg::Request { id, method, .. } => (id, method),
                other => panic!("expected request, got {other:?}"),
            };
            assert_eq!(method, "ping");
            let mut bytes = serde_json::to_vec(&WireMsg::Response {
                id,
                result: json!({"pong": true}),
            })
            .unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).await.unwrap();
            write.flush().await.unwrap();
        });

        let mut client = IpcClient::connect(&paths).await.unwrap();
        client
            .send(&WireMsg::Request {
                id: 1,
                method: "ping".to_string(),
                params: json!({}),
            })
            .await
            .unwrap();

        let response = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    response = client.recv() => break response.unwrap(),
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            }
        })
        .await
        .expect("response should survive repeated cancellation");

        let WireMsg::Response { id, result } = response else {
            panic!("expected response, got {response:?}");
        };
        assert_eq!(id, 1);
        assert_eq!(result["pong"], "hello");

        let result = client.call("ping", json!({})).await.unwrap();
        assert_eq!(result, json!({"pong": true}));

        daemon.await.unwrap();
        let _ = std::fs::remove_dir_all(&home);
    }
}
