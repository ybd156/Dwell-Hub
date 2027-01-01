//! H.264 基础工具：Annex-B 拆分、AVCC 转换、SPS 解析（宽高 / profile / level）、avcC 构造。

/// 一个访问单元（Annex-B 字节流，含起始码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    pub data: Vec<u8>,
    /// 相对流起点的毫秒时间戳。
    pub pts_ms: u64,
    pub keyframe: bool,
}

/// 去掉 Annex-B 起始码，返回各 NAL 单元（不含起始码）。
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut start: Option<usize> = None;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                let mut end = i;
                // 4 字节起始码的前导 0 属于分隔符
                if end > s && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > s {
                    out.push(&data[s..end]);
                }
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < data.len() {
            out.push(&data[s..]);
        }
    }
    out
}

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

/// Annex-B → AVCC（每个 NAL 前加 4 字节大端长度）。
pub fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let nals = split_annexb(data);
    let mut out = Vec::with_capacity(data.len() + 4 * nals.len());
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// 去掉防竞争字节（00 00 03 → 00 00）。
pub fn unescape_rbsp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // 比特位置
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn bit(&mut self) -> Option<u32> {
        let byte = self.pos / 8;
        if byte >= self.data.len() {
            return None;
        }
        let shift = 7 - (self.pos % 8);
        self.pos += 1;
        Some(((self.data[byte] >> shift) & 1) as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        loop {
            let b = self.bit()?;
            if b == 1 {
                break;
            }
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = if zeros == 0 { 0 } else { self.bits(zeros)? };
        Some(((1u32 << zeros) - 1) + rest)
    }
    fn se(&mut self) -> Option<i32> {
        let u = self.ue()?;
        Some(if u % 2 == 1 { ((u + 1) / 2) as i32 } else { -((u / 2) as i32) })
    }
    fn skip_scaling_list(&mut self, size: usize) -> Option<()> {
        let mut last = 8i32;
        let mut next = 8i32;
        for _ in 0..size {
            if next != 0 {
                let delta = self.se()?;
                next = (last + delta + 256) % 256;
            }
            last = if next == 0 { last } else { next };
        }
        Some(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpsInfo {
    pub width: u32,
    pub height: u32,
    pub profile_idc: u8,
    pub constraint: u8,
    pub level_idc: u8,
}

/// 解析 SPS（`sps` 含 1 字节 NAL 头）。
pub fn parse_sps(sps: &[u8]) -> Option<SpsInfo> {
    if sps.len() < 4 || nal_type(sps) != 7 {
        return None;
    }
    let rbsp = unescape_rbsp(&sps[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)? as u8;
    let constraint = r.bits(8)? as u8;
    let level_idc = r.bits(8)? as u8;
    let _sps_id = r.ue()?;
    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = r.bit()? == 1;
        }
        let _bit_depth_luma = r.ue()?;
        let _bit_depth_chroma = r.ue()?;
        let _qpprime = r.bit()?;
        if r.bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.bit()? == 1 {
                    r.skip_scaling_list(if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let _log2_max_frame_num = r.ue()?;
    let poc_type = r.ue()?;
    if poc_type == 0 {
        let _ = r.ue()?;
    } else if poc_type == 1 {
        let _ = r.bit()?;
        let _ = r.se()?;
        let _ = r.se()?;
        let n = r.ue()?;
        for _ in 0..n {
            let _ = r.se()?;
        }
    }
    let _max_num_ref_frames = r.ue()?;
    let _gaps = r.bit()?;
    let width_mbs = r.ue()? + 1;
    let height_map_units = r.ue()? + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        let _ = r.bit()?;
    }
    let _direct_8x8 = r.bit()?;
    let mut crop_left = 0u32;
    let mut crop_right = 0u32;
    let mut crop_top = 0u32;
    let mut crop_bottom = 0u32;
    if r.bit()? == 1 {
        crop_left = r.ue()?;
        crop_right = r.ue()?;
        crop_top = r.ue()?;
        crop_bottom = r.ue()?;
    }
    let _vui = r.bit()?;

    let (sub_w, sub_h) = match chroma_format_idc {
        0 => (1, 2),          // 单色：CropUnitX=1, CropUnitY=2-frame_mbs_only
        1 => (2, 2),          // 4:2:0
        2 => (2, 1),          // 4:2:2
        3 if separate_colour_plane => (1, 1),
        _ => (1, 1),          // 4:4:4
    };
    let frame_factor = 2 - frame_mbs_only;
    let width = width_mbs * 16 - (crop_left + crop_right) * sub_w;
    let height = (2 - frame_mbs_only) * height_map_units * 16 - (crop_top + crop_bottom) * sub_h * frame_factor;
    Some(SpsInfo {
        width,
        height,
        profile_idc,
        constraint,
        level_idc,
    })
}

/// 构造 avcC（AVCDecoderConfigurationRecord）负载（不含 box 头）。
pub fn avcc_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(11 + sps.len() + pps.len());
    v.push(1); // configurationVersion
    v.push(sps.get(1).copied().unwrap_or(0x42)); // AVCProfileIndication
    v.push(sps.get(2).copied().unwrap_or(0)); // profile_compatibility
    v.push(sps.get(3).copied().unwrap_or(0x1f)); // AVCLevelIndication
    v.push(0xff); // 4 字节 NAL 长度
    v.push(0xe1); // 1 个 SPS
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1); // 1 个 PPS
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    v
}

/// RFC 6381 codec 字符串，例如 `avc1.42E01F`。
pub fn codec_string(info: &SpsInfo) -> String {
    format!(
        "avc1.{:02X}{:02X}{:02X}",
        info.profile_idc, info.constraint, info.level_idc
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 常见的 1280x720 Baseline SPS（profile 0x42, level 0x1F），带 emulation prevention。
    const SPS_1080: &[u8] = &[
        0x67, 0x42, 0xC0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40,
        0x00, 0x00, 0x0C, 0x83, 0xC6, 0x0C, 0xA8,
    ];

    #[test]
    fn parses_720p_sps() {
        let info = parse_sps(SPS_1080).expect("sps");
        assert_eq!(info.width, 1280, "width");
        assert_eq!(info.height, 720, "height");
        assert_eq!(info.profile_idc, 0x42);
        assert_eq!(info.level_idc, 0x1F);
        assert_eq!(codec_string(&info), "avc1.42C01F");
    }

    #[test]
    fn splits_annexb_and_converts_to_avcc() {
        let mut data = vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xCE, 0, 0, 0, 1, 0x65, 0x88, 0x84];
        let nals = split_annexb(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x42]);
        assert_eq!(nals[1], &[0x68, 0xCE]);
        assert_eq!(nals[2], &[0x65, 0x88, 0x84]);
        let avcc = annexb_to_avcc(&data);
        assert_eq!(&avcc[..6], &[0, 0, 0, 2, 0x67, 0x42]);
        data.clear();
    }

    #[test]
    fn avcc_record_layout() {
        let sps = [0x67, 0x42, 0xC0, 0x1F, 0xAA];
        let pps = [0x68, 0xCE, 0x3C, 0x80];
        let c = avcc_config(&sps, &pps);
        assert_eq!(&c[..5], &[1, 0x42, 0xC0, 0x1F, 0xFF]);
        assert_eq!(c[5], 0xE1);
        assert_eq!(&c[6..8], &[0, 5]);
        assert_eq!(&c[8..13], &sps);
        assert_eq!(c[13], 1);
        assert_eq!(&c[14..16], &[0, 4]);
        assert_eq!(&c[16..], &pps);
    }
}
