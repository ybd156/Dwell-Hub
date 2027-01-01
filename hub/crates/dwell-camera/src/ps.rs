//! PS（MPEG-2 Program Stream）解复用：GB28181 的 RTP 负载通常是 PS 流。
//! 只做预览需要的部分：拆出视频 PES，按 PTS / 新的 PS pack 切分为访问单元（Annex-B H.264）。

use crate::h264::{nal_type, split_annexb};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsFrame {
    /// Annex-B 字节流（一个访问单元，可能含多个 NAL）。
    pub data: Vec<u8>,
    /// 相对首帧的毫秒时间戳（PES 未带 PTS 时为 None）。
    pub pts_ms: Option<u64>,
    /// 是否含 IDR（NAL 类型 5）。
    pub keyframe: bool,
}

/// 判断 Annex-B 访问单元是否含 IDR 切片。
pub fn annexb_keyframe(data: &[u8]) -> bool {
    split_annexb(data).iter().any(|nal| nal_type(nal) == 5)
}

pub struct PsDemuxer {
    buf: Vec<u8>,
    au: Vec<u8>,
    first_pts: Option<u64>,
    au_pts_ms: Option<u64>,
    out: std::collections::VecDeque<PsFrame>,
}

impl Default for PsDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl PsDemuxer {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            au: Vec::new(),
            first_pts: None,
            au_pts_ms: None,
            out: std::collections::VecDeque::new(),
        }
    }

    /// 是否已经见到过 PS pack 头（用于判断数据像不像 PS 流）。
    pub fn is_synced(&self) -> bool {
        self.first_pts.is_some() || !self.buf.is_empty() && self.buf.len() >= 14 && self.buf[0..3] == [0, 0, 1] && self.buf[3] == 0xBA
    }

    /// 喂入一段 PS 字节，返回已经切分出的完整访问单元。
    pub fn push(&mut self, data: &[u8]) -> Vec<PsFrame> {
        if data.is_empty() {
            // 空输入 = 流结束：把正在累积的访问单元冲刷出来
            self.process();
            self.flush_au();
            return self.out.drain(..).collect();
        }
        self.buf.extend_from_slice(data);
        self.process();
        self.out.drain(..).collect()
    }

    fn flush_au(&mut self) {
        if self.au.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.au);
        // 去掉尾部填充的 0x00 / 0xFF 填充字节不影响 Annex-B；保留原始数据
        let keyframe = annexb_keyframe(&data);
        self.out.push_back(PsFrame {
            data,
            pts_ms: self.au_pts_ms.take(),
            keyframe,
        });
    }

    fn pts_to_ms(&mut self, pts: u64) -> u64 {
        let first = *self.first_pts.get_or_insert(pts);
        pts.saturating_sub(first) / 90
    }

    fn process(&mut self) {
        loop {
            if self.buf.is_empty() {
                return;
            }
            // 对齐到起始码 00 00 01
            let prefix = find_prefix(&self.buf);
            match prefix {
                None => {
                    // 保留末尾可能是起始码前缀的 2 个字节
                    let keep = self.buf.len().min(2);
                    let cut = self.buf.len() - keep;
                    if cut > 0 {
                        self.buf.drain(..cut);
                    }
                    return;
                }
                Some(p) if p > 0 => {
                    self.buf.drain(..p);
                }
                _ => {}
            }
            if self.buf.len() < 4 {
                return;
            }
            let code = self.buf[3];
            match code {
                0xBA => {
                    // pack header：14 字节 + stuffing
                    if self.buf.len() < 14 {
                        return;
                    }
                    let stuffing = (self.buf[13] & 0x07) as usize;
                    let total = 14 + stuffing;
                    if self.buf.len() < total {
                        return;
                    }
                    // pack 头不切帧：同一帧的 SPS/PPS/IDR 可能分布在多个 pack 里，按 PTS 变化切分
                    self.buf.drain(..total);
                }
                0xB9 => {
                    self.flush_au();
                    self.buf.drain(..4);
                }
                0xBB | 0xBC | 0xBE | 0xBF => {
                    if self.buf.len() < 6 {
                        return;
                    }
                    let len = u16::from_be_bytes([self.buf[4], self.buf[5]]) as usize;
                    let total = 6 + len;
                    if self.buf.len() < total {
                        return;
                    }
                    self.buf.drain(..total);
                }
                0xBD | 0xC0..=0xDF => {
                    // 私有流 / 音频：跳过
                    if self.buf.len() < 6 {
                        return;
                    }
                    let len = u16::from_be_bytes([self.buf[4], self.buf[5]]) as usize;
                    let total = 6 + len;
                    if self.buf.len() < total {
                        return;
                    }
                    self.buf.drain(..total);
                }
                0xE0..=0xEF => {
                    if self.buf.len() < 6 {
                        return;
                    }
                    let len = u16::from_be_bytes([self.buf[4], self.buf[5]]) as usize;
                    let total = if len == 0 {
                        // 长度不限的视频 PES：延伸到下一个系统层起始码
                        match find_next_system_start(&self.buf, 6) {
                            Some(q) => q,
                            None => return, // 等更多数据
                        }
                    } else {
                        6 + len
                    };
                    if self.buf.len() < total {
                        return;
                    }
                    let payload = &self.buf[6..total];
                    let (pts, body) = parse_pes_payload(payload);
                    let body: Vec<u8> = body.to_vec();
                    if let Some(pts) = pts {
                        let ms = self.pts_to_ms(pts);
                        // PTS 变化才切帧：同帧的 SPS/PPS 等辅助 PES 往往带相同 PTS 或不带 PTS
                        if !self.au.is_empty() && self.au_pts_ms.is_some_and(|cur| cur != ms) {
                            self.flush_au();
                        }
                        if self.au_pts_ms.is_none() {
                            self.au_pts_ms = Some(ms);
                        }
                    }
                    self.au.extend_from_slice(&body);
                    self.buf.drain(..total);
                }
                _ => {
                    // 未知起始码：跳过这 4 个字节重新同步
                    self.buf.drain(..4);
                }
            }
        }
    }
}

fn find_prefix(buf: &[u8]) -> Option<usize> {
    if buf.len() < 3 {
        return None;
    }
    (0..=buf.len() - 3).find(|&i| buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1)
}

/// 从 `from` 起找下一个系统层 / 视频 / 音频起始码位置（不匹配则 None）。
fn find_next_system_start(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() < from + 4 {
        return None;
    }
    (from..=buf.len() - 4).find(|&i| {
        buf[i] == 0
            && buf[i + 1] == 0
            && buf[i + 2] == 1
            && matches!(buf[i + 3], 0xB9 | 0xBA | 0xBB | 0xBD | 0xBE | 0xBF | 0xC0..=0xEF)
    })
}

/// 解析 PES 头：返回 (PTS@90kHz, 负载)。
pub fn parse_pes_payload(p: &[u8]) -> (Option<u64>, &[u8]) {
    if p.len() < 3 {
        return (None, &[]);
    }
    if p[0] & 0xC0 == 0x80 {
        let flags = p[1];
        let hlen = p[2] as usize;
        let pts = if flags & 0x80 != 0 && p.len() >= 8 {
            Some(decode_pts(&p[3..8]))
        } else {
            None
        };
        let start = 3 + hlen;
        if start <= p.len() {
            (pts, &p[start..])
        } else {
            (None, &[])
        }
    } else {
        (None, p)
    }
}

/// 5 字节 PTS 字段 → 33 位 90kHz 时钟。
pub fn decode_pts(b: &[u8]) -> u64 {
    (((b[0] >> 1) & 0x07) as u64) << 30
        | (b[1] as u64) << 22
        | (((b[2] >> 1) & 0x7F) as u64) << 15
        | (b[3] as u64) << 7
        | ((b[4] >> 1) & 0x7F) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_header() -> Vec<u8> {
        // 0x000001BA + 10 字节 pack header（stuffing=0）
        vec![0x00, 0x00, 0x01, 0xBA, 0x44, 0x00, 0x04, 0x00, 0x04, 0x01, 0x01, 0x89, 0xC3, 0xF8]
    }

    fn pts_bytes(pts: u64) -> [u8; 5] {
        [
            0x21 | (((pts >> 30) & 0x07) as u8) << 1,
            (pts >> 22) as u8,
            0x01 | (((pts >> 15) & 0x7F) as u8) << 1,
            (pts >> 7) as u8,
            0x01 | ((pts & 0x7F) as u8) << 1,
        ]
    }

    fn video_pes(pts: Option<u64>, payload: &[u8]) -> Vec<u8> {
        let mut pes_payload = Vec::new();
        if let Some(p) = pts {
            pes_payload.push(0x80);
            pes_payload.push(0x80);
            pes_payload.push(5);
            pes_payload.extend_from_slice(&pts_bytes(p));
        } else {
            pes_payload.push(0x80);
            pes_payload.push(0x00);
            pes_payload.push(0);
        }
        pes_payload.extend_from_slice(payload);
        let mut v = vec![0x00, 0x00, 0x01, 0xE0];
        v.extend_from_slice(&(pes_payload.len() as u16).to_be_bytes());
        v.extend_from_slice(&pes_payload);
        v
    }

    fn nal(nal_type_bits: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x60 | nal_type_bits];
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn decodes_pts_field() {
        let pts = 0x1_2345_6789 & 0x1_FFFF_FFFF;
        let b = pts_bytes(pts);
        assert_eq!(decode_pts(&b), pts);
        assert_eq!(decode_pts(&[0x21, 0x00, 0x01, 0x00, 0x01]), 0);
    }

    #[test]
    fn splits_frames_on_pts_and_pack() {
        let mut d = PsDemuxer::new();
        let mut ps = Vec::new();
        ps.extend(pack_header());
        ps.extend(video_pes(Some(90000), &nal(7, &[0x42, 0x00, 0x1F])));
        ps.extend(video_pes(None, &nal(8, &[0xCE])));
        ps.extend(video_pes(Some(90000), &nal(5, &[0x88, 0x84, 0x00])));
        // 第二帧：新 pack + 非 IDR
        ps.extend(pack_header());
        ps.extend(video_pes(Some(90000 + 3600), &nal(1, &[0x9A, 0x01])));
        // 逐字节喂入也能拼出完整帧
        let mut frames = Vec::new();
        for chunk in ps.chunks(7) {
            frames.extend(d.push(chunk));
        }
        frames.extend(d.push(&[]));
        // 最后一帧在下一个 pack 时冲刷；没有后续数据时仍在累积中
        assert_eq!(frames.len(), 2);
        assert!(frames[0].keyframe);
        assert_eq!(frames[0].pts_ms, Some(0));
        assert_eq!(frames[1].pts_ms, Some(40));
        assert!(!frames[1].keyframe);
        assert_eq!(frames[1].data, nal(1, &[0x9A, 0x01]));
    }

    #[test]
    fn skips_system_audio_and_private_streams() {
        let mut d = PsDemuxer::new();
        let mut ps = Vec::new();
        ps.extend(pack_header());
        // system header
        ps.extend_from_slice(&[0, 0, 1, 0xBB, 0x00, 0x06, 1, 2, 3, 4, 5, 6]);
        // 音频 PES
        ps.extend_from_slice(&[0, 0, 1, 0xC0, 0x00, 0x04, 0x80, 0x00, 0x00, 0xAA]);
        // 私有流
        ps.extend_from_slice(&[0, 0, 1, 0xBD, 0x00, 0x03, 1, 2, 3]);
        ps.extend(video_pes(Some(0), &nal(5, &[0x11, 0x22])));
        ps.extend_from_slice(&[0, 0, 1, 0xB9]);
        let frames = d.push(&ps);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].keyframe);
        assert_eq!(frames[0].data, nal(5, &[0x11, 0x22]));
    }

    #[test]
    fn handles_zero_length_video_pes() {
        let mut d = PsDemuxer::new();
        let mut ps = Vec::new();
        ps.extend(pack_header());
        // 长度 0：延伸到下一个起始码
        let payload = nal(5, &[0xAA, 0xBB]);
        ps.extend_from_slice(&[0, 0, 1, 0xE0, 0x00, 0x00, 0x80, 0x80, 0x05]);
        ps.extend_from_slice(&pts_bytes(180000));
        ps.extend_from_slice(&payload);
        ps.extend_from_slice(&[0, 0, 1, 0xB9]);
        let frames = d.push(&ps);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, payload);
    }

    #[test]
    fn garbage_between_frames_is_tolerated() {
        let mut d = PsDemuxer::new();
        let mut ps = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00];
        ps.extend(pack_header());
        ps.extend(video_pes(Some(0), &nal(5, &[1, 2, 3])));
        ps.extend_from_slice(&[0, 0, 1, 0xB9]);
        let frames = d.push(&ps);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, nal(5, &[1, 2, 3]));
    }
}
