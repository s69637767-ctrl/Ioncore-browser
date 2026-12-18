//! Local embeddings for history search. A pure-Rust MiniLM (`all-MiniLM-L6-v2`)
//! runtime loads externally supplied `model.safetensors` + `vocab.txt` files;
//! when no model is installed the deterministic trigram-hash fallback keeps the
//! vector index usable. Inference runs on a dedicated OS thread with a bounded
//! queue so the UI and storage threads never perform model work.

use std::{
    collections::HashMap,
    f32::consts::SQRT_2,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender, TrySendError},
    thread::{self, JoinHandle},
};

pub const EMBEDDING_DIMENSIONS: usize = 384;

const MODEL_HIDDEN: usize = 384;
const MODEL_HEADS: usize = 12;
const MODEL_HEAD_DIM: usize = 32;
const MODEL_LAYERS: usize = 6;
const MODEL_INTERMEDIATE: usize = 1536;
const MODEL_POSITIONS: usize = 512;
const MODEL_MAX_TOKENS: usize = 128;
const MODEL_LAYER_NORM_EPS: f32 = 1e-12;
const EMBED_QUEUE: usize = 16;

fn hash_gram(chars: &[char]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &ch in chars {
        for byte in u32::from(ch).to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn accumulate(vector: &mut [f32], gram: &[char]) {
    let hash = hash_gram(gram);
    let bucket = (hash as usize) % vector.len();
    let sign = if hash & (1 << 63) == 0 { 1.0 } else { -1.0 };
    vector[bucket] += sign;
}

/// Deterministic fallback embedding used when no external model is present.
pub fn embed(text: &str) -> Vec<f32> {
    let chars: Vec<char> = text
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    let mut vector = vec![0.0f32; EMBEDDING_DIMENSIONS];
    if chars.is_empty() {
        return vector;
    }
    if chars.len() < 3 {
        accumulate(&mut vector, &chars);
    } else {
        for window in chars.windows(3) {
            accumulate(&mut vector, window);
        }
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    } else {
        // Two identical grams can cancel; fall back to a tiny deterministic
        // direction rather than emitting a zero vector from non-empty text.
        vector[0] = 1.0 / SQRT_2;
        vector[1] = 1.0 / SQRT_2;
    }
    vector
}

struct Tensor {
    data: Vec<f32>,
}

struct TensorMeta {
    dtype: String,
    shape: Vec<u64>,
    start: usize,
    end: usize,
}

struct Json<'a> {
    input: &'a str,
    index: usize,
}

impl<'a> Json<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, index: 0 }
    }

    fn skip_ws(&mut self) {
        let rest = &self.input[self.index..];
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        self.index += rest.len() - trimmed.len();
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.input.as_bytes().get(self.index).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.index += 1;
            Ok(())
        } else {
            Err("malformed safetensors header".into())
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.input[self.index..].chars().next() else {
                return Err("unterminated header string".into());
            };
            self.index += ch.len_utf8();
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(escape) = self.input[self.index..].chars().next() else {
                        return Err("unterminated header escape".into());
                    };
                    self.index += escape.len_utf8();
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let end = self.index + 4;
                            let hex = self
                                .input
                                .get(self.index..end)
                                .ok_or("short header unicode escape")?;
                            let code = u16::from_str_radix(hex, 16)
                                .map_err(|_| "invalid header unicode escape")?;
                            self.index = end;
                            let decoded = char::from_u32(u32::from(code))
                                .ok_or("invalid header codepoint")?;
                            out.push(decoded);
                        }
                        _ => return Err("invalid header escape".into()),
                    }
                }
                ch if ch.is_control() => return Err("control byte in header string".into()),
                ch => out.push(ch),
            }
        }
    }

    fn unsigned(&mut self) -> Result<u64, String> {
        self.skip_ws();
        let start = self.index;
        while let Some(byte) = self.input.as_bytes().get(self.index) {
            if byte.is_ascii_digit() {
                self.index += 1;
            } else {
                break;
            }
        }
        if start == self.index {
            return Err("expected header integer".into());
        }
        self.input[start..self.index]
            .parse::<u64>()
            .map_err(|_| "invalid header integer".into())
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek() {
            Some(b'"') => {
                self.string()?;
            }
            Some(b'{') => {
                self.index += 1;
                if self.peek() == Some(b'}') {
                    self.index += 1;
                    return Ok(());
                }
                loop {
                    self.string()?;
                    self.expect(b':')?;
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b'}') => {
                            self.index += 1;
                            return Ok(());
                        }
                        _ => return Err("malformed header object".into()),
                    }
                }
            }
            Some(b'[') => {
                self.index += 1;
                if self.peek() == Some(b']') {
                    self.index += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b']') => {
                            self.index += 1;
                            return Ok(());
                        }
                        _ => return Err("malformed header array".into()),
                    }
                }
            }
            Some(b't') if self.input[self.index..].starts_with("true") => self.index += 4,
            Some(b'f') if self.input[self.index..].starts_with("false") => self.index += 5,
            Some(b'n') if self.input[self.index..].starts_with("null") => self.index += 4,
            Some(b'-' | b'0'..=b'9') => {
                while let Some(byte) = self.input.as_bytes().get(self.index) {
                    if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                        self.index += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => return Err("malformed header value".into()),
        }
        Ok(())
    }

    fn number_array(&mut self) -> Result<Vec<u64>, String> {
        self.expect(b'[')?;
        let mut values = Vec::new();
        if self.peek() == Some(b']') {
            self.index += 1;
            return Ok(values);
        }
        loop {
            values.push(self.unsigned()?);
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b']') => {
                    self.index += 1;
                    return Ok(values);
                }
                _ => return Err("malformed header number array".into()),
            }
        }
    }

    fn tensor_meta(&mut self) -> Result<TensorMeta, String> {
        self.expect(b'{')?;
        let mut dtype = None;
        let mut shape = None;
        let mut offsets = None;
        if self.peek() == Some(b'}') {
            return Err("empty tensor metadata".into());
        }
        loop {
            let key = self.string()?;
            self.expect(b':')?;
            match key.as_str() {
                "dtype" => dtype = Some(self.string()?),
                "shape" => shape = Some(self.number_array()?),
                "data_offsets" => {
                    let values = self.number_array()?;
                    if values.len() != 2 {
                        return Err("invalid data_offsets".into());
                    }
                    let start = usize::try_from(values[0]).map_err(|_| "offset overflow")?;
                    let end = usize::try_from(values[1]).map_err(|_| "offset overflow")?;
                    offsets = Some((start, end));
                }
                _ => self.skip_value()?,
            }
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b'}') => break,
                _ => return Err("malformed tensor metadata".into()),
            }
        }
        self.expect(b'}')?;
        let dtype = dtype.ok_or("tensor metadata missing dtype")?;
        let shape = shape.ok_or("tensor metadata missing shape")?;
        let (start, end) = offsets.ok_or("tensor metadata missing data_offsets")?;
        if start > end {
            return Err("invalid tensor data_offsets".into());
        }
        Ok(TensorMeta {
            dtype,
            shape,
            start,
            end,
        })
    }
}

struct Safetensors {
    bytes: Vec<u8>,
    data_start: usize,
    metas: HashMap<String, TensorMeta>,
}

fn parse_safetensors_header(header: &str) -> Result<HashMap<String, TensorMeta>, String> {
    let mut json = Json::new(header);
    json.expect(b'{')?;
    let mut metas = HashMap::new();
    if json.peek() == Some(b'}') {
        return Err("empty safetensors header".into());
    }
    loop {
        let key = json.string()?;
        json.expect(b':')?;
        if key == "__metadata__" {
            json.skip_value()?;
        } else {
            let meta = json.tensor_meta()?;
            metas.insert(key, meta);
        }
        match json.peek() {
            Some(b',') => json.index += 1,
            Some(b'}') => break,
            _ => return Err("malformed safetensors header object".into()),
        }
    }
    Ok(metas)
}

impl Safetensors {
    fn open(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
        if bytes.len() < 8 {
            return Err("safetensors file is too short".into());
        }
        let mut length = [0u8; 8];
        length.copy_from_slice(&bytes[..8]);
        let header_len =
            usize::try_from(u64::from_le_bytes(length)).map_err(|_| "header length overflow")?;
        let data_start = 8usize
            .checked_add(header_len)
            .ok_or("safetensors header overflow")?;
        if data_start > bytes.len() {
            return Err("safetensors header is truncated".into());
        }
        let header = std::str::from_utf8(&bytes[8..data_start])
            .map_err(|_| "safetensors header is not UTF-8")?;
        let metas = parse_safetensors_header(header)?;
        Ok(Self {
            bytes,
            data_start,
            metas,
        })
    }

    fn find(&self, name: &str) -> Result<&TensorMeta, String> {
        if let Some(meta) = self.metas.get(name) {
            return Ok(meta);
        }
        let prefixed = format!("bert.{name}");
        self.metas
            .get(&prefixed)
            .ok_or_else(|| format!("missing tensor {name}"))
    }

    fn shape(&self, name: &str) -> Result<Vec<usize>, String> {
        let meta = self.find(name)?;
        meta.shape
            .iter()
            .map(|value| usize::try_from(*value).map_err(|_| "shape dimension overflow".into()))
            .collect()
    }

    fn tensor(&self, name: &str, expected: &[usize]) -> Result<Tensor, String> {
        let meta = self.find(name)?;
        if meta.dtype != "F32" {
            return Err(format!("tensor {name} is {}, expected F32", meta.dtype));
        }
        let shape = self.shape(name)?;
        if shape.as_slice() != expected {
            return Err(format!(
                "tensor {name} has shape {shape:?}, expected {expected:?}"
            ));
        }
        let end = self
            .data_start
            .checked_add(meta.end)
            .ok_or("tensor offset overflow")?;
        let start = self
            .data_start
            .checked_add(meta.start)
            .ok_or("tensor offset overflow")?;
        if end > self.bytes.len() || start > end {
            return Err(format!("tensor {name} data is out of bounds"));
        }
        let elements = shape
            .iter()
            .try_fold(1usize, |total, value| total.checked_mul(*value))
            .ok_or("tensor shape overflow")?;
        if end - start != elements.saturating_mul(4) {
            return Err(format!("tensor {name} length does not match shape"));
        }
        let mut data = Vec::with_capacity(elements);
        let (chunks, _) = self.bytes[start..end].as_chunks::<4>();
        for chunk in chunks {
            data.push(f32::from_le_bytes(*chunk));
        }
        Ok(Tensor { data })
    }
}

struct Linear {
    out: usize,
    inp: usize,
    weight: Vec<f32>,
    bias: Vec<f32>,
}

impl Linear {
    fn load(reader: &Safetensors, prefix: &str, out: usize, inp: usize) -> Result<Self, String> {
        let weight = reader
            .tensor(&format!("{prefix}.weight"), &[out, inp])?
            .data;
        let bias = reader.tensor(&format!("{prefix}.bias"), &[out])?.data;
        Ok(Self {
            out,
            inp,
            weight,
            bias,
        })
    }

    fn forward(&self, input: &[f32], seq: usize) -> Vec<f32> {
        let mut output = vec![0.0f32; seq.saturating_mul(self.out)];
        for token in 0..seq {
            let x = &input[token * self.inp..(token + 1) * self.inp];
            let y = &mut output[token * self.out..(token + 1) * self.out];
            for (index, row) in self.weight.chunks_exact(self.inp).enumerate() {
                let mut sum = self.bias[index];
                for (weight, value) in row.iter().zip(x.iter()) {
                    sum += weight * value;
                }
                y[index] = sum;
            }
        }
        output
    }
}

struct LayerNorm {
    weight: Vec<f32>,
    bias: Vec<f32>,
}

impl LayerNorm {
    fn load(reader: &Safetensors, prefix: &str) -> Result<Self, String> {
        let weight = reader
            .tensor(&format!("{prefix}.weight"), &[MODEL_HIDDEN])?
            .data;
        let bias = reader
            .tensor(&format!("{prefix}.bias"), &[MODEL_HIDDEN])?
            .data;
        Ok(Self { weight, bias })
    }

    fn forward(&self, input: &[f32], seq: usize) -> Vec<f32> {
        let mut output = vec![0.0f32; seq.saturating_mul(MODEL_HIDDEN)];
        for token in 0..seq {
            let x = &input[token * MODEL_HIDDEN..(token + 1) * MODEL_HIDDEN];
            let y = &mut output[token * MODEL_HIDDEN..(token + 1) * MODEL_HIDDEN];
            let mean = x.iter().sum::<f32>() / MODEL_HIDDEN as f32;
            let variance = x
                .iter()
                .map(|value| {
                    let delta = value - mean;
                    delta * delta
                })
                .sum::<f32>()
                / MODEL_HIDDEN as f32;
            let inverse = (variance + MODEL_LAYER_NORM_EPS).sqrt().recip();
            for index in 0..MODEL_HIDDEN {
                y[index] = (x[index] - mean) * inverse * self.weight[index] + self.bias[index];
            }
        }
        output
    }
}

struct Layer {
    query: Linear,
    key: Linear,
    value: Linear,
    attention_output: Linear,
    attention_norm: LayerNorm,
    intermediate: Linear,
    output_dense: Linear,
    output_norm: LayerNorm,
}

impl Layer {
    fn load(reader: &Safetensors, index: usize) -> Result<Self, String> {
        let base = format!("encoder.layer.{index}");
        Ok(Self {
            query: Linear::load(
                reader,
                &format!("{base}.attention.self.query"),
                MODEL_HIDDEN,
                MODEL_HIDDEN,
            )?,
            key: Linear::load(
                reader,
                &format!("{base}.attention.self.key"),
                MODEL_HIDDEN,
                MODEL_HIDDEN,
            )?,
            value: Linear::load(
                reader,
                &format!("{base}.attention.self.value"),
                MODEL_HIDDEN,
                MODEL_HIDDEN,
            )?,
            attention_output: Linear::load(
                reader,
                &format!("{base}.attention.output.dense"),
                MODEL_HIDDEN,
                MODEL_HIDDEN,
            )?,
            attention_norm: LayerNorm::load(reader, &format!("{base}.attention.output.LayerNorm"))?,
            intermediate: Linear::load(
                reader,
                &format!("{base}.intermediate.dense"),
                MODEL_INTERMEDIATE,
                MODEL_HIDDEN,
            )?,
            output_dense: Linear::load(
                reader,
                &format!("{base}.output.dense"),
                MODEL_HIDDEN,
                MODEL_INTERMEDIATE,
            )?,
            output_norm: LayerNorm::load(reader, &format!("{base}.output.LayerNorm"))?,
        })
    }

    fn forward(&self, input: &[f32], seq: usize) -> Vec<f32> {
        let query = self.query.forward(input, seq);
        let key = self.key.forward(input, seq);
        let value = self.value.forward(input, seq);
        let scale = 1.0 / (MODEL_HEAD_DIM as f32).sqrt();
        let mut context = vec![0.0f32; seq.saturating_mul(MODEL_HIDDEN)];
        let mut scores = vec![0.0f32; seq];
        for head in 0..MODEL_HEADS {
            let offset = head * MODEL_HEAD_DIM;
            for token in 0..seq {
                let q = &query
                    [token * MODEL_HIDDEN + offset..token * MODEL_HIDDEN + offset + MODEL_HEAD_DIM];
                for other in 0..seq {
                    let k = &key[other * MODEL_HIDDEN + offset
                        ..other * MODEL_HIDDEN + offset + MODEL_HEAD_DIM];
                    let mut dot = 0.0f32;
                    for index in 0..MODEL_HEAD_DIM {
                        dot += q[index] * k[index];
                    }
                    scores[other] = dot * scale;
                }
                let maximum = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let mut sum = 0.0f32;
                for score in &mut scores {
                    let exponent = (*score - maximum).exp();
                    *score = exponent;
                    sum += exponent;
                }
                let inverse = if sum > 0.0 { sum.recip() } else { 0.0 };
                for other in 0..seq {
                    let probability = scores[other] * inverse;
                    if probability == 0.0 {
                        continue;
                    }
                    let v = &value[other * MODEL_HIDDEN + offset
                        ..other * MODEL_HIDDEN + offset + MODEL_HEAD_DIM];
                    let out = &mut context[token * MODEL_HIDDEN + offset
                        ..token * MODEL_HIDDEN + offset + MODEL_HEAD_DIM];
                    for index in 0..MODEL_HEAD_DIM {
                        out[index] += probability * v[index];
                    }
                }
            }
        }
        let projected = self.attention_output.forward(&context, seq);
        let mut residual = vec![0.0f32; seq.saturating_mul(MODEL_HIDDEN)];
        for index in 0..residual.len() {
            residual[index] = projected[index] + input[index];
        }
        let normalized = self.attention_norm.forward(&residual, seq);
        let hidden = self.intermediate.forward(&normalized, seq);
        let mut activated = vec![0.0f32; seq.saturating_mul(MODEL_INTERMEDIATE)];
        for (index, value) in hidden.iter().copied().enumerate() {
            activated[index] = gelu(value);
        }
        let output = self.output_dense.forward(&activated, seq);
        let mut combined = vec![0.0f32; seq.saturating_mul(MODEL_HIDDEN)];
        for index in 0..combined.len() {
            combined[index] = output[index] + normalized[index];
        }
        self.output_norm.forward(&combined, seq)
    }
}

fn erf(value: f32) -> f32 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let x = value.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let polynomial = t
        * (0.254_829_6
            + t * (-0.284_496_72 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
    sign * (1.0 - polynomial * (-x * x).exp())
}

fn gelu(value: f32) -> f32 {
    0.5 * value * (1.0 + erf(value / SQRT_2))
}

struct WordPiece {
    vocab: HashMap<String, u32>,
    cls: u32,
    sep: u32,
    unk: u32,
}

impl WordPiece {
    fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let mut vocab = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            let token = line.trim_end_matches('\r').to_owned();
            if !token.is_empty() {
                let id = u32::try_from(index).map_err(|_| "vocab id overflow")?;
                vocab.insert(token, id);
            }
        }
        let cls = *vocab.get("[CLS]").ok_or("vocab is missing [CLS]")?;
        let sep = *vocab.get("[SEP]").ok_or("vocab is missing [SEP]")?;
        let unk = *vocab.get("[UNK]").ok_or("vocab is missing [UNK]")?;
        Ok(Self {
            vocab,
            cls,
            sep,
            unk,
        })
    }

    fn basic_tokens(text: &str) -> Vec<String> {
        let lowered = text.to_lowercase();
        let mut words = Vec::new();
        let mut current = String::new();
        for ch in lowered.chars() {
            if ch.is_whitespace() || ch.is_control() || ch == '\u{fffd}' || ch == '\u{0}' {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            } else if !ch.is_alphanumeric() {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
                words.push(ch.to_string());
            } else {
                current.push(ch);
            }
        }
        if !current.is_empty() {
            words.push(current);
        }
        words
    }

    fn encode(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::with_capacity(MODEL_MAX_TOKENS);
        ids.push(self.cls);
        for word in Self::basic_tokens(text) {
            let chars: Vec<char> = word.chars().collect();
            if chars.is_empty() {
                continue;
            }
            if chars.len() > 100 {
                ids.push(self.unk);
                continue;
            }
            let mut start = 0usize;
            let mut pieces = Vec::new();
            let mut failed = false;
            while start < chars.len() {
                let mut end = chars.len();
                let mut found = None;
                while start < end {
                    let candidate: String = chars[start..end].iter().collect();
                    let lookup = if start == 0 {
                        candidate
                    } else {
                        format!("##{candidate}")
                    };
                    if let Some(id) = self.vocab.get(&lookup) {
                        found = Some((*id, end));
                        break;
                    }
                    end -= 1;
                }
                match found {
                    Some((id, end)) => {
                        pieces.push(id);
                        start = end;
                    }
                    None => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                ids.push(self.unk);
            } else {
                ids.extend(pieces);
            }
            if ids.len() + 1 >= MODEL_MAX_TOKENS {
                break;
            }
        }
        if ids.len() >= MODEL_MAX_TOKENS {
            ids.truncate(MODEL_MAX_TOKENS - 1);
        }
        ids.push(self.sep);
        ids
    }
}

struct MiniLm {
    word_embeddings: Vec<f32>,
    position_embeddings: Vec<f32>,
    token_type_embeddings: Vec<f32>,
    embedding_norm: LayerNorm,
    layers: Vec<Layer>,
    vocab_size: usize,
    tokenizer: WordPiece,
}

impl MiniLm {
    fn load(directory: &Path) -> Result<Self, String> {
        let weights_path = directory.join("model.safetensors");
        let vocab_path = directory.join("vocab.txt");
        let reader = Safetensors::open(&weights_path)?;
        let tokenizer = WordPiece::load(&vocab_path)?;

        let word_shape = reader.shape("embeddings.word_embeddings.weight")?;
        if word_shape.len() != 2 || word_shape[1] != MODEL_HIDDEN {
            return Err("unexpected word embeddings shape".into());
        }
        let vocab_size = word_shape[0];
        let word_embeddings = reader
            .tensor("embeddings.word_embeddings.weight", &word_shape)?
            .data;
        let position_embeddings = reader
            .tensor(
                "embeddings.position_embeddings.weight",
                &[MODEL_POSITIONS, MODEL_HIDDEN],
            )?
            .data;
        let token_type_embeddings = reader
            .tensor(
                "embeddings.token_type_embeddings.weight",
                &[2, MODEL_HIDDEN],
            )?
            .data;
        let embedding_norm = LayerNorm::load(&reader, "embeddings.LayerNorm")?;
        let mut layers = Vec::with_capacity(MODEL_LAYERS);
        for index in 0..MODEL_LAYERS {
            layers.push(Layer::load(&reader, index)?);
        }
        Ok(Self {
            word_embeddings,
            position_embeddings,
            token_type_embeddings,
            embedding_norm,
            layers,
            vocab_size,
            tokenizer,
        })
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let mut tokens = self.tokenizer.encode(text);
        if tokens.len() > MODEL_MAX_TOKENS {
            tokens.truncate(MODEL_MAX_TOKENS);
            if let Some(last) = tokens.last_mut() {
                *last = self.tokenizer.sep;
            }
        }
        for token in &tokens {
            if (*token as usize) >= self.vocab_size {
                return Err("tokenizer id exceeds embedding table".into());
            }
        }
        let seq = tokens.len();
        let mut input = vec![0.0f32; seq * MODEL_HIDDEN];
        for (position, token) in tokens.iter().enumerate() {
            let word = &self.word_embeddings
                [(*token as usize) * MODEL_HIDDEN..((*token as usize) + 1) * MODEL_HIDDEN];
            let pos =
                &self.position_embeddings[position * MODEL_HIDDEN..(position + 1) * MODEL_HIDDEN];
            let type_token = &self.token_type_embeddings[..MODEL_HIDDEN];
            let out = &mut input[position * MODEL_HIDDEN..(position + 1) * MODEL_HIDDEN];
            for index in 0..MODEL_HIDDEN {
                out[index] = word[index] + pos[index] + type_token[index];
            }
        }
        let mut hidden = self.embedding_norm.forward(&input, seq);
        for layer in &self.layers {
            hidden = layer.forward(&hidden, seq);
        }
        let mut pooled = vec![0.0f32; MODEL_HIDDEN];
        for token in 0..seq {
            for index in 0..MODEL_HIDDEN {
                pooled[index] += hidden[token * MODEL_HIDDEN + index];
            }
        }
        let inverse = (seq.max(1) as f32).recip();
        for value in &mut pooled {
            *value *= inverse;
        }
        let norm = pooled.iter().map(|value| value * value).sum::<f32>().sqrt();
        if !norm.is_finite() || norm <= 0.0 {
            return Err("model returned a degenerate embedding".into());
        }
        for value in &mut pooled {
            *value /= norm;
        }
        Ok(pooled)
    }
}

pub enum EmbedCommand {
    Text {
        text: String,
        reply: SyncSender<Result<Vec<f32>, String>>,
    },
    Stop,
}

/// SHA-256 (FIPS 180-4) pure-Rust implementation for model download
/// verification. No external crypto crates are used.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    length: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buffered: 0,
            length: 0,
        }
    }

    fn compress(&mut self, block: &[u8]) {
        let mut w = [0u32; 64];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                block[index * 4],
                block[index * 4 + 1],
                block[index * 4 + 2],
                block[index * 4 + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add((data.len() as u64) * 8);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            self.compress(block);
            data = rest;
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.length;
        self.update(&[0x80]);
        self.length = bits;
        while self.buffered != 56 {
            self.update(&[0]);
            self.length = bits;
        }
        for byte in bits.to_be_bytes() {
            self.buffer[self.buffered] = byte;
            self.buffered += 1;
        }
        let block = self.buffer;
        self.compress(&block);
        let mut digest = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }
}

fn decode_hex_const(text: &str) -> [u8; 32] {
    const fn digit(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => 15,
        }
    }
    let bytes = text.as_bytes();
    let mut out = [0u8; 32];
    let mut index = 0;
    while index < 32 {
        out[index] = (digit(bytes[index * 2]) << 4) | digit(bytes[index * 2 + 1]);
        index += 1;
    }
    out
}

#[cfg(test)]
fn decode_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out[index] = ((high << 4) | low) as u8;
    }
    Some(out)
}

const MODEL_WEIGHTS_BYTES: u64 = 90_868_376;
const MODEL_WEIGHTS_SHA256: &str =
    "53aa51172d142c89d9012cce15ae4d6cc0ca6895895114379cac4fab128d9db";
const MODEL_VOCAB_BYTES: u64 = 231_508;
const MODEL_VOCAB_SHA256: &str = "07eced375cec144d27c9002413e339478dec958f92fddbc551f295c992038a3";
const MODEL_BASE_URL: &str =
    "https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/main";
const MODEL_MAX_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;

struct ModelFile {
    name: &'static str,
    bytes: u64,
    sha256: [u8; 32],
}

fn model_files() -> [ModelFile; 2] {
    [
        ModelFile {
            name: "model.safetensors",
            bytes: MODEL_WEIGHTS_BYTES,
            sha256: decode_hex_const(MODEL_WEIGHTS_SHA256),
        },
        ModelFile {
            name: "vocab.txt",
            bytes: MODEL_VOCAB_BYTES,
            sha256: decode_hex_const(MODEL_VOCAB_SHA256),
        },
    ]
}

async fn stream_to_file(
    client: &ioncore_net::HttpsClient,
    url: &str,
    destination: &Path,
    expected: &ModelFile,
) -> Result<(), String> {
    let temporary = destination.with_extension("part");
    let file = fs::File::create(&temporary).map_err(|error| error.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let result = {
        let mut sink = |data: &[u8]| -> std::io::Result<()> {
            hasher.update(data);
            total = total.saturating_add(data.len() as u64);
            if total > expected.bytes {
                return Err(std::io::Error::other("model file exceeds pinned size"));
            }
            std::io::Write::write_all(&mut writer, data)
        };
        client
            .get_stream(url, MODEL_MAX_DOWNLOAD_BYTES, &mut sink)
            .await
    };
    if let Err(error) = std::io::Write::flush(&mut writer) {
        return Err(error.to_string());
    }
    drop(writer);
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    if total != expected.bytes {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "{}: downloaded {total} bytes, expected {}",
            expected.name, expected.bytes
        ));
    }
    if hasher.finish() != expected.sha256 {
        let _ = fs::remove_file(&temporary);
        return Err(format!("{}: SHA-256 mismatch", expected.name));
    }
    fs::rename(&temporary, destination).map_err(|error| error.to_string())
}

/// Downloads the pinned MiniLM model into the profile cache through the strict
/// DoH HTTPS client. Existing verified files are left untouched. Runs on the
/// storage thread; the UI thread never performs network I/O.
pub async fn ensure_model(profile: &crate::Profile) -> Result<PathBuf, String> {
    if profile.is_private() {
        return Err("model download is disabled in private mode".into());
    }
    let Some(directory) = profile.model_directory() else {
        return Err("profile has no data directory".into());
    };
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let client = profile.https_client().map_err(|error| error.to_string())?;
    let mut changed = false;
    for file in model_files() {
        let destination = directory.join(file.name);
        if let Ok(existing) = fs::read(&destination) {
            let mut hasher = Sha256::new();
            hasher.update(&existing);
            if hasher.finish() == file.sha256 {
                continue;
            }
        }
        stream_to_file(
            &client,
            &format!("{MODEL_BASE_URL}/{}", file.name),
            &destination,
            &file,
        )
        .await?;
        changed = true;
    }
    let _ = changed;
    Ok(directory)
}

pub struct Embedder {
    commands: Option<SyncSender<EmbedCommand>>,
    thread: Option<JoinHandle<()>>,
}

fn model_directory() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("IONCORE_EMBEDDING_MODEL_DIR") {
        return Some(PathBuf::from(explicit));
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(base.join("ioncore").join("models").join("all-MiniLM-L6-v2"))
}

/// Shared-data model location used when the profile cache has no model yet.
pub fn fallback_model_directory() -> Option<PathBuf> {
    if std::env::var_os("IONCORE_EMBEDDING_MODEL_DIR").is_some() {
        return None;
    }
    model_directory()
}

impl Embedder {
    pub fn spawn() -> Self {
        Self::spawn_for(model_directory())
    }

    pub fn spawn_for(directory: Option<PathBuf>) -> Self {
        let (commands, receiver) = mpsc::sync_channel::<EmbedCommand>(EMBED_QUEUE);
        let thread = thread::Builder::new()
            .name("ioncore-embed".into())
            .spawn(move || {
                let mut model = None;
                if let Some(directory) = directory {
                    match MiniLm::load(&directory) {
                        Ok(loaded) => {
                            tracing::info!(
                                path = %directory.display(),
                                "loaded MiniLM embedding model"
                            );
                            model = Some(loaded);
                        }
                        Err(error) => {
                            tracing::info!(
                                %error,
                                path = %directory.display(),
                                "MiniLM model unavailable; using deterministic trigram embedding fallback"
                            );
                        }
                    }
                } else {
                    tracing::info!(
                        "no embedding model directory; using deterministic trigram embedding fallback"
                    );
                }
                while let Ok(command) = receiver.recv() {
                    match command {
                        EmbedCommand::Text { text, reply } => {
                            let result = match model.as_ref() {
                                Some(model) => match model.embed(&text) {
                                    Ok(vector) => Ok(vector),
                                    Err(error) => {
                                        tracing::warn!(%error, "MiniLM inference failed; using fallback");
                                        Ok(embed(&text))
                                    }
                                },
                                None => Ok(embed(&text)),
                            };
                            let _ = reply.send(result);
                        }
                        EmbedCommand::Stop => break,
                    }
                }
            })
            .ok();
        Self {
            commands: Some(commands),
            thread,
        }
    }

    pub fn embed_blocking(&self, text: &str) -> Result<Vec<f32>, String> {
        let Some(sender) = self.commands.as_ref() else {
            return Err("embedder is closed".into());
        };
        let (reply, receiver) = mpsc::sync_channel(1);
        match sender.try_send(EmbedCommand::Text {
            text: text.to_owned(),
            reply,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err("embedder queue is full".into()),
            Err(TrySendError::Disconnected(_)) => return Err("embedder stopped".into()),
        }
        receiver
            .recv()
            .map_err(|_| "embedder reply channel closed".to_owned())?
    }

    pub fn shutdown(&mut self) {
        if let Some(sender) = self.commands.take() {
            let _ = sender.try_send(EmbedCommand::Stop);
            drop(sender);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Embedder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_is_deterministic_normalized_and_layout_sensitive() {
        let first = embed("Rust Browser");
        let second = embed("rust browser");
        assert_eq!(first, second);
        assert_eq!(first.len(), EMBEDDING_DIMENSIONS);
        assert!(first.iter().all(|value| value.is_finite()));
        let norm = first.iter().map(|value| value * value).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        assert!(embed("").iter().all(|value| *value == 0.0));
        assert_ne!(embed("rust"), embed("browser"));
        let empty = embed("   ");
        assert!(empty.iter().all(|value| *value == 0.0));
    }

    #[test]
    fn shared_trigrams_produce_positive_similarity() {
        let query = embed("rust");
        let relevant = embed("Rust language");
        let unrelated = embed("banana");
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(dot(&query, &relevant) > 0.0);
        assert!(dot(&query, &relevant) > dot(&query, &unrelated));
    }

    #[test]
    fn wordpiece_splits_punctuation_and_unknown_tokens() {
        let mut vocab = HashMap::new();
        vocab.insert("[CLS]".to_owned(), 0);
        vocab.insert("[SEP]".to_owned(), 1);
        vocab.insert("[UNK]".to_owned(), 2);
        vocab.insert("rust".to_owned(), 3);
        vocab.insert("##lang".to_owned(), 4);
        vocab.insert(".".to_owned(), 5);
        let tokenizer = WordPiece {
            vocab,
            cls: 0,
            sep: 1,
            unk: 2,
        };
        assert_eq!(tokenizer.encode("Rustlang."), vec![0, 3, 4, 5, 1]);
        assert_eq!(tokenizer.encode("zzz"), vec![0, 2, 1]);
    }

    #[test]
    fn safetensors_header_parses_tensors_and_metadata() -> Result<(), String> {
        let header = r#"{"__metadata__":{"format":"pt"},"a":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#;
        let metas = parse_safetensors_header(header)?;
        let tensor = metas.get("a").ok_or("missing tensor metadata")?;
        assert_eq!(tensor.dtype, "F32");
        assert_eq!(tensor.shape, vec![2]);
        assert_eq!((tensor.start, tensor.end), (0, 8));
        Ok(())
    }

    #[test]
    #[ignore = "requires all-MiniLM-L6-v2 files; set IONCORE_EMBEDDING_MODEL_DIR"]
    fn minilm_ranks_related_text_above_unrelated() -> Result<(), String> {
        let directory = std::env::var_os("IONCORE_EMBEDDING_MODEL_DIR")
            .map(PathBuf::from)
            .ok_or("IONCORE_EMBEDDING_MODEL_DIR is not set")?;
        let model = MiniLm::load(&directory)?;
        let query = model.embed("rust browser engine")?;
        let related = model.embed("browser written in the Rust language")?;
        let unrelated = model.embed("banana bread recipe")?;
        assert_eq!(query.len(), EMBEDDING_DIMENSIONS);
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(dot(&query, &related) > dot(&query, &unrelated));
        assert_eq!(query, model.embed("rust browser engine")?);
        Ok(())
    }

    #[test]
    fn sha256_matches_reference_vectors() {
        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        let digest = hasher
            .finish()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut hasher = Sha256::new();
        hasher.update(&[b'a'; 1_000_000] as &[u8; 1_000_000]);
        let digest = hasher
            .finish()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            digest,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert_eq!(decode_hex(&digest).map(|bytes| bytes.len()), Some(32));
    }

    #[test]
    fn embedder_thread_falls_back_without_model() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let mut embedder = Embedder::spawn_for(Some(root.path().join("missing")));
        let text = "Rust browser";
        let vector = embedder.embed_blocking(text)?;
        assert_eq!(vector, embed(text));
        assert_eq!(vector.len(), EMBEDDING_DIMENSIONS);
        embedder.shutdown();
        Ok(())
    }
}
