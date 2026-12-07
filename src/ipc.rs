use anyhow::{Context, Result, bail};
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, Name, ToFsName, ToNsName,
    tokio::{Stream, prelude::*},
};
use serde_json::Value;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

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
    reader: BufReader<ReadHalf<Stream>>,
    writer: WriteHalf<Stream>,
    next_id: u64,
    pending_events: VecDeque<WireMsg>,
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
            reader: BufReader::new(read),
            writer: write,
            next_id: 1,
            pending_events: VecDeque::new(),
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

        loop {
            match self.recv().await? {
                WireMsg::Response { id: rid, result } if rid == id => return Ok(result),
                WireMsg::Error {
                    id: rid,
                    code,
                    message,
                } if rid == id => bail!("daemon 返回错误 [{code}]: {message}"),
                msg @ WireMsg::Event { .. } => self.pending_events.push_back(msg),
                other => bail!("意外的 daemon 消息: {other:?}"),
            }
        }
    }

    pub async fn next_event(&mut self) -> Result<WireMsg> {
        if let Some(msg) = self.pending_events.pop_front() {
            return Ok(msg);
        }
        match self.recv().await? {
            msg @ WireMsg::Event { .. } => Ok(msg),
            other => bail!("期待事件，收到: {other:?}"),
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
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await?;
        if n == 0 {
            bail!("daemon 已断开连接");
        }
        serde_json::from_str(line.trim_end()).context("解析 daemon 消息失败")
    }
}
