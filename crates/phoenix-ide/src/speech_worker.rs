use std::{
    io::{self, Read, Write},
    path::Path,
};
use transcribe_cpp::{Backend, Model, ModelOptions, RunOptions};

const MAX_PCM: usize = 25 * 16000 * 2;
const MAX_TEXT: usize = 65536;

pub(super) fn run() -> i32 {
    transcribe_cpp::disable_logging();
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [name, path] = args.as_slice() else {
        return 2;
    };
    let Some(id) = name.to_str() else { return 2 };
    let (arch, variant, language) = match id {
        "cohere-transcribe-03-2026" => ("cohere_asr", id, Some("en".into())),
        "whisper-large-v3-turbo-gguf" => ("whisper", "whisper-large-v3-turbo", None),
        _ => return 2,
    };
    let Ok(model) = Model::load_with(
        Path::new(path),
        &ModelOptions {
            backend: Backend::Metal,
            ..Default::default()
        },
    ) else {
        return 3;
    };
    if model.arch() != arch || model.variant() != variant {
        return 3;
    }
    let Ok(mut session) = model.session() else {
        return 3;
    };
    let options = RunOptions {
        language,
        ..Default::default()
    };
    let result = serve(io::stdin().lock(), io::stdout().lock(), id, |samples| {
        session
            .run(samples, &options)
            .map(|result| result.text)
            .map_err(|_| ())
    });
    if result.is_ok() {
        0
    } else {
        4
    }
}

fn reply(output: &mut impl Write, text: &str) -> Result<(), ()> {
    if text.len() > MAX_TEXT {
        return Err(());
    }
    let len = u32::try_from(text.len()).map_err(|_| ())?;
    output.write_all(&len.to_le_bytes()).map_err(|_| ())?;
    output.write_all(text.as_bytes()).map_err(|_| ())?;
    output.flush().map_err(|_| ())
}

fn serve(
    mut input: impl Read,
    mut output: impl Write,
    id: &str,
    mut decode: impl FnMut(&[f32]) -> Result<String, ()>,
) -> Result<(), ()> {
    reply(&mut output, &format!("loaded:{id}"))?;
    loop {
        let mut header = [0; 4];
        if input.read(&mut header[..1]).map_err(|_| ())? == 0 {
            return Ok(());
        }
        input.read_exact(&mut header[1..]).map_err(|_| ())?;
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_PCM || !len.is_multiple_of(2) {
            return Err(());
        }
        let mut data = vec![0; len];
        input.read_exact(&mut data).map_err(|_| ())?;
        let samples: Vec<_> = data
            .chunks_exact(2)
            .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32768.0)
            .collect();
        if samples.iter().any(|x| x.abs() > 0.001) {
            reply(&mut output, &decode(&samples)?)?;
        } else {
            reply(&mut output, "")?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_frames_keep_one_decoder_and_never_mix_results() {
        let mut out = Vec::new();
        let stream = [2, 0, 0, 0, 0, 64, 2, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 128];
        let mut calls = 0;
        serve(stream.as_slice(), &mut out, "x", |samples| {
            calls += 1;
            assert_eq!(samples.len(), 1);
            Ok(if samples[0] > 0.0 {
                "a".into()
            } else {
                "b".into()
            })
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(out, b"\x08\0\0\0loaded:x\x01\0\0\0a\0\0\0\0\x01\0\0\0b");
    }
    #[test]
    fn incomplete_or_failed_frames_emit_no_partial_text() {
        for stream in [
            vec![0],
            vec![0; 4],
            vec![1, 0, 0, 0, 0],
            vec![255; 4],
            vec![2, 0, 0, 0, 0],
            vec![2, 0, 0, 0, 0, 64],
        ] {
            let mut out = Vec::new();
            assert!(serve(stream.as_slice(), &mut out, "x", |_| Err(())).is_err());
            assert_eq!(out, b"\x08\0\0\0loaded:x");
        }
    }
}
