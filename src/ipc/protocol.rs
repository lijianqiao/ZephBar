//! `ZephIndexSvc` 命名管道精简二进制协议 (`ZIPC`)
//!
//! 实现流程：
//! 1. 请求帧严格限制最大 `MAX_REQUEST_FRAME_BYTES = 4096`（与架构安全边界一致），防恶意畸形大包；
//! 2. 固定 12 字节包头：`magic("ZIPC") + version(u16) + op_or_status(u16) + payload_len(u32)`；
//! 3. 仅定义 3 条只读指令：`PING`（探活与索引量）、`QUERY`（带过滤类型与数量上限搜索）、`STATS`（索引统计），
//!    绝不提供任何写文件、删文件或命令执行指令。

#[cfg(test)]
use std::io::Read;

use crate::error::{ZephError, ZephResult};

/// 命名管道路径
pub const ZEPH_INDEX_PIPE_NAME: &str = r"\\.\pipe\ZephIndexSvc";

const MAGIC: [u8; 4] = *b"ZIPC";
const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 12;

/// 单次请求帧最大字节数（4KB 硬上限）
pub const MAX_REQUEST_FRAME_BYTES: usize = 4096;
/// 单次响应帧最大字节数（256KB 上限，满足 Top-100 路径回传）
pub const MAX_RESPONSE_FRAME_BYTES: usize = 256 * 1024;

pub const OP_PING: u16 = 1;
pub const OP_QUERY: u16 = 2;
pub const OP_STATS: u16 = 3;

pub const STATUS_OK: u16 = 0;
pub const STATUS_ERR: u16 = 1;

/// IPC 文件命中记录（与 `local_walk`/`everything` 结构对齐，避免直接依赖 UI）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcFileHit {
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
    pub mtime_sec: u32,
}

/// 客户端请求（仅限 3 条只读操作）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcRequest {
    Ping,
    Stats,
    Query {
        filter: u8,
        limit: u32,
        query: String,
    },
}

/// 服务端响应
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcResponse {
    Pong {
        indexed_count: u64,
        ready: bool,
    },
    Stats {
        indexed_count: u64,
        drive_count: u32,
    },
    QueryHits(Vec<IpcFileHit>),
    Error(String),
}

impl IpcRequest {
    /// 编码为 `ZIPC` 二进制帧，若超出 4096 字节上限则自动安全截断或报错
    pub fn encode(&self) -> ZephResult<Vec<u8>> {
        let (op, payload) = match self {
            Self::Ping => (OP_PING, Vec::new()),
            Self::Stats => (OP_STATS, Vec::new()),
            Self::Query {
                filter,
                limit,
                query,
            } => {
                let q_bytes = query.as_bytes();
                let mut p = Vec::with_capacity(7 + q_bytes.len());
                p.push(*filter);
                p.extend_from_slice(&limit.to_le_bytes());
                let q_len = u16::try_from(q_bytes.len())
                    .map_err(|_| ZephError::Init("IPC 查询词过长".to_string()))?;
                p.extend_from_slice(&q_len.to_le_bytes());
                p.extend_from_slice(q_bytes);
                (OP_QUERY, p)
            }
        };

        let total = HEADER_LEN + payload.len();
        if total > MAX_REQUEST_FRAME_BYTES {
            return Err(ZephError::Init(format!(
                "IPC 请求帧超出 4KB 上限 ({total} bytes)"
            )));
        }
        Ok(encode_frame(op, &payload))
    }

    pub fn decode(frame: &[u8]) -> ZephResult<Self> {
        if frame.len() > MAX_REQUEST_FRAME_BYTES {
            return Err(ZephError::Init("IPC 请求超出 4KB 限制".to_string()));
        }
        let (op, payload) = decode_frame_parts(frame, MAX_REQUEST_FRAME_BYTES)?;
        match op {
            OP_PING => Ok(Self::Ping),
            OP_STATS => Ok(Self::Stats),
            OP_QUERY => {
                if payload.len() < 7 {
                    return Err(ZephError::Init("IPC QUERY 载荷不完整".to_string()));
                }
                let filter = payload[0];
                let limit = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let q_len = u16::from_le_bytes([payload[5], payload[6]]) as usize;
                if payload.len() < 7 + q_len {
                    return Err(ZephError::Init("IPC QUERY 字符串截断".to_string()));
                }
                let query = String::from_utf8(payload[7..7 + q_len].to_vec())
                    .map_err(|_| ZephError::Init("IPC QUERY 非有效 UTF-8".to_string()))?;
                Ok(Self::Query {
                    filter,
                    limit,
                    query,
                })
            }
            other => Err(ZephError::Init(format!("未知 IPC 指令: {other}"))),
        }
    }
}

impl IpcResponse {
    pub fn encode(&self) -> ZephResult<Vec<u8>> {
        let (status, mut payload) = match self {
            Self::Pong {
                indexed_count,
                ready,
            } => {
                let mut p = Vec::with_capacity(9);
                p.extend_from_slice(&indexed_count.to_le_bytes());
                p.push(u8::from(*ready));
                (STATUS_OK, p)
            }
            Self::Stats {
                indexed_count,
                drive_count,
            } => {
                let mut p = Vec::with_capacity(12);
                p.extend_from_slice(&indexed_count.to_le_bytes());
                p.extend_from_slice(&drive_count.to_le_bytes());
                (STATUS_OK, p)
            }
            Self::QueryHits(hits) => {
                let mut p = Vec::new();
                let mut written = 0u32;
                p.extend_from_slice(&0u32.to_le_bytes());
                for hit in hits {
                    let name_b = hit.name.as_bytes();
                    let path_b = hit.full_path.as_bytes();
                    let Ok(n_len) = u16::try_from(name_b.len()) else {
                        continue;
                    };
                    let Ok(p_len) = u16::try_from(path_b.len()) else {
                        continue;
                    };
                    let entry_bytes = 9 + name_b.len() + path_b.len();
                    if HEADER_LEN + p.len() + entry_bytes > MAX_RESPONSE_FRAME_BYTES {
                        break;
                    }
                    p.push(u8::from(hit.is_dir));
                    p.extend_from_slice(&hit.mtime_sec.to_le_bytes());
                    p.extend_from_slice(&n_len.to_le_bytes());
                    p.extend_from_slice(name_b);
                    p.extend_from_slice(&p_len.to_le_bytes());
                    p.extend_from_slice(path_b);
                    written += 1;
                }
                p[0..4].copy_from_slice(&written.to_le_bytes());
                (STATUS_OK, p)
            }
            Self::Error(msg) => (STATUS_ERR, msg.as_bytes().to_vec()),
        };

        if HEADER_LEN + payload.len() > MAX_RESPONSE_FRAME_BYTES {
            payload.truncate(MAX_RESPONSE_FRAME_BYTES - HEADER_LEN);
        }
        Ok(encode_frame(status, &payload))
    }

    pub fn decode(frame: &[u8], op_hint: u16) -> ZephResult<Self> {
        let (status, payload) = decode_frame_parts(frame, MAX_RESPONSE_FRAME_BYTES)?;
        if status != STATUS_OK {
            return Ok(Self::Error(String::from_utf8_lossy(payload).into_owned()));
        }
        match op_hint {
            OP_PING => {
                if payload.len() < 9 {
                    return Err(ZephError::Init("PING 响应过短".to_string()));
                }
                let Some(&cnt_bytes) = payload.first_chunk::<8>() else {
                    return Err(ZephError::Init("PING 响应解析失败".to_string()));
                };
                let indexed_count = u64::from_le_bytes(cnt_bytes);
                let ready = payload[8] != 0;
                Ok(Self::Pong {
                    indexed_count,
                    ready,
                })
            }
            OP_STATS => {
                let (Some(&cnt_bytes), Some(&drv_bytes)) = (
                    payload.first_chunk::<8>(),
                    payload.get(8..12).and_then(|s| s.first_chunk::<4>()),
                ) else {
                    return Err(ZephError::Init("STATS 响应过短".to_string()));
                };
                let indexed_count = u64::from_le_bytes(cnt_bytes);
                let drive_count = u32::from_le_bytes(drv_bytes);
                Ok(Self::Stats {
                    indexed_count,
                    drive_count,
                })
            }
            OP_QUERY => {
                let Some(&cnt_bytes) = payload.first_chunk::<4>() else {
                    return Err(ZephError::Init("QUERY 响应过短".to_string()));
                };
                let count = u32::from_le_bytes(cnt_bytes) as usize;
                let mut pos = 4usize;
                let mut hits = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    if pos + 9 > payload.len() {
                        break;
                    }
                    let is_dir = payload[pos] != 0;
                    let Some(&mtime_bytes) = payload
                        .get(pos + 1..pos + 5)
                        .and_then(|s| s.first_chunk::<4>())
                    else {
                        break;
                    };
                    let mtime_sec = u32::from_le_bytes(mtime_bytes);
                    let n_len = u16::from_le_bytes([payload[pos + 5], payload[pos + 6]]) as usize;
                    pos += 7;
                    if pos + n_len + 2 > payload.len() {
                        break;
                    }
                    let name = String::from_utf8_lossy(&payload[pos..pos + n_len]).into_owned();
                    pos += n_len;
                    let p_len = u16::from_le_bytes([payload[pos], payload[pos + 1]]) as usize;
                    pos += 2;
                    if pos + p_len > payload.len() {
                        break;
                    }
                    let full_path =
                        String::from_utf8_lossy(&payload[pos..pos + p_len]).into_owned();
                    pos += p_len;
                    hits.push(IpcFileHit {
                        name,
                        full_path,
                        is_dir,
                        mtime_sec,
                    });
                }
                Ok(Self::QueryHits(hits))
            }
            _ => Err(ZephError::Init("无效的响应类型".to_string())),
        }
    }
}

/// 从同步字节流读取单个合法 `ZIPC` 帧（严格检验长度上限防止 OOM）
#[cfg(test)]
pub fn read_frame<R: Read>(reader: &mut R, max_bytes: usize) -> ZephResult<Vec<u8>> {
    let mut header = [0u8; HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|e| ZephError::Init(format!("读取 IPC 头失败: {e}")))?;
    if header[0..4] != MAGIC {
        return Err(ZephError::Init("IPC 魔数校验失败".to_string()));
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != VERSION {
        return Err(ZephError::Init(format!("不支持的 IPC 版本: {version}")));
    }
    let payload_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    let total = HEADER_LEN + payload_len;
    if total > max_bytes {
        return Err(ZephError::Init(format!(
            "IPC 帧大小 {total} 超出限制 {max_bytes}"
        )));
    }
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&header);
    if payload_len > 0 {
        let start = frame.len();
        frame.resize(total, 0);
        reader
            .read_exact(&mut frame[start..])
            .map_err(|e| ZephError::Init(format!("读取 IPC 载荷失败: {e}")))?;
    }
    Ok(frame)
}

fn encode_frame(op_or_status: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(HEADER_LEN + payload.len());
    buf.extend_from_slice(&MAGIC);
    buf.extend_from_slice(&VERSION.to_le_bytes());
    buf.extend_from_slice(&op_or_status.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

fn decode_frame_parts(frame: &[u8], max_bytes: usize) -> ZephResult<(u16, &[u8])> {
    if frame.len() < HEADER_LEN || frame.len() > max_bytes {
        return Err(ZephError::Init("IPC 帧长度越界".to_string()));
    }
    if frame[0..4] != MAGIC {
        return Err(ZephError::Init("IPC 魔数不匹配".to_string()));
    }
    let version = u16::from_le_bytes([frame[4], frame[5]]);
    if version != VERSION {
        return Err(ZephError::Init(format!("不支持的 IPC 版本: {version}")));
    }
    let code = u16::from_le_bytes([frame[6], frame[7]]);
    let payload_len = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]) as usize;
    if frame.len() < HEADER_LEN + payload_len {
        return Err(ZephError::Init("IPC 载荷不完整".to_string()));
    }
    Ok((code, &frame[HEADER_LEN..HEADER_LEN + payload_len]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn request_and_response_roundtrip_should_work() {
        let req = IpcRequest::Query {
            filter: 1,
            limit: 30,
            query: "架构设计.md".into(),
        };
        let encoded = req.encode().expect("encode request");
        assert!(encoded.len() <= MAX_REQUEST_FRAME_BYTES);
        let decoded = IpcRequest::decode(&encoded).expect("decode request");
        assert_eq!(req, decoded);

        let resp = IpcResponse::QueryHits(vec![IpcFileHit {
            name: "架构设计.md".into(),
            full_path: r"D:\docs\架构设计.md".into(),
            is_dir: false,
            mtime_sec: 123456,
        }]);
        let r_bytes = resp.encode().expect("encode response");
        let r_dec = IpcResponse::decode(&r_bytes, OP_QUERY).expect("decode response");
        assert_eq!(resp, r_dec);
    }

    #[test]
    fn oversize_and_corrupt_frames_must_be_rejected() {
        let too_long = "a".repeat(MAX_REQUEST_FRAME_BYTES);
        let req = IpcRequest::Query {
            filter: 0,
            limit: 10,
            query: too_long,
        };
        assert!(req.encode().is_err());

        // 伪造超大长度头应在 read_exact 前直接拦截，防止内存分配放大
        let mut malicious = Vec::new();
        malicious.extend_from_slice(b"ZIPC");
        malicious.extend_from_slice(&1u16.to_le_bytes());
        malicious.extend_from_slice(&OP_QUERY.to_le_bytes());
        malicious.extend_from_slice(&(10_000_000u32).to_le_bytes());
        let mut cursor = Cursor::new(malicious);
        assert!(read_frame(&mut cursor, MAX_REQUEST_FRAME_BYTES).is_err());
    }
}
