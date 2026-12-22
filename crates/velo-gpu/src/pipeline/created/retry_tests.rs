use super::super::make;
use super::registration_tests::TestDir;
use super::*;
use std::fs;
use std::io;
use std::iter;
use std::slice;

const INJECTED_ERROR: &str = "injected shader write failure";

struct FailAfter {
    file: fs::File,
    remaining: usize,
}

impl Write for FailAfter {
    fn write(&mut self, raw_bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 && !raw_bytes.is_empty() {
            return Err(io::Error::other(INJECTED_ERROR));
        }
        let total = self
            .file
            .write(&raw_bytes[..raw_bytes.len().min(self.remaining)])?;
        self.remaining -= total;
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn note_shader(noted: &Mutex<Option<Noted>>, shader: &Arc<Shader>) {
    let mut record = Record::new(false);
    record.shader(shader);
    let lookup_key = make::key_of(iter::once((shader.stage, shader.hash.as_str())), None);
    noted
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .note(&lookup_key, &record, slice::from_ref(shader));
}

fn check_containers(raw_bytes: &[u8], expected: &[&Arc<Shader>]) -> u64 {
    let mut expected = expected.iter();
    let entire = visit_shaders(raw_bytes, |digest, content| {
        let shader = expected
            .next()
            .expect("unexpected or duplicate shader record");
        assert_eq!(&digest.to_hex()[..16], shader.hash.as_str());
        assert_eq!(content.len(), shader.container.len());
        assert!(
            content == shader.container.as_slice(),
            "wrong bytes for shader {}",
            shader.hash
        );
    });
    assert!(expected.next().is_none(), "missing shader record");
    entire
}

#[test]
fn retry_replaces_a_partial_shader_write_before_publishing_recipes() {
    let scratch = TestDir::new();
    let folder = scratch.0.as_path();
    let existing = super::super::shader("compute", b"already committed shader");
    let first = super::super::shader("compute", &vec![0x31; 256 * 1024]);
    let second = super::super::shader("compute", &vec![0x72; 256 * 1024]);
    let noted = Mutex::new(Some(Noted::default()));
    let mut disk = None;
    let shaders_path = folder.join(SHADERS_FILE);
    let recipes_path = folder.join(FILE);

    note_shader(&noted, &existing);
    assert_eq!(
        save_to(folder, &mut disk, &noted, append_shaders)
            .unwrap()
            .unwrap(),
        (1, 1)
    );
    let shaders_before = fs::read(&shaders_path).unwrap();
    let recipes_before = fs::read(&recipes_path).unwrap();

    note_shader(&noted, &first);
    note_shader(&noted, &second);
    let through_first = 4 + first.container.len();
    let fail_after = through_first + 4 + second.container.len() / 2;
    let failed = save_to(folder, &mut disk, &noted, |file_path, entire, shaders| {
        assert_eq!(entire, shaders_before.len() as u64);
        let file = FailAfter {
            file: open_at(file_path, entire)?,
            remaining: fail_after,
        };
        let mut output = buffered_writer(file);
        let entire = write_records(
            &mut output,
            entire,
            SHADERS_TAG,
            shaders.iter().map(|shader| shader.container.as_slice()),
        )?;
        output.flush()?;
        Ok(entire)
    });
    assert_eq!(failed.unwrap().unwrap_err().to_string(), INJECTED_ERROR);
    let partial = fs::read(&shaders_path).unwrap();
    assert_eq!(partial.len(), shaders_before.len() + fail_after);
    assert!(partial.starts_with(&shaders_before));
    let complete_prefix = (shaders_before.len() + through_first) as u64;
    assert_eq!(
        check_containers(&partial, &[&existing, &first]),
        complete_prefix
    );
    assert_eq!(
        shader_index(&shaders_path).unwrap(),
        (
            HashSet::from([existing.hash.clone(), first.hash.clone()]),
            complete_prefix
        )
    );
    assert_eq!(fs::read(&recipes_path).unwrap(), recipes_before);

    assert_eq!(
        save_to(folder, &mut disk, &noted, append_shaders)
            .unwrap()
            .unwrap(),
        (2, 3)
    );
    let saved_shaders = fs::read(&shaders_path).unwrap();
    let expected_shaders = [&existing, &first, &second];
    assert_eq!(
        check_containers(&saved_shaders, &expected_shaders),
        saved_shaders.len() as u64
    );
    let saved_recipes = fs::read(&recipes_path).unwrap();
    let (recipes, entire) = parse(&saved_recipes);
    assert_eq!(entire, saved_recipes.len() as u64);
    assert_eq!(recipes.len(), expected_shaders.len());
    for (recipe, shader) in recipes.iter().zip(expected_shaders) {
        assert_eq!(
            recipe.shaders.as_slice(),
            &[(shader.stage, shader.hash.clone())]
        );
    }
}

fn save_draws(folder: &Path, disk: &mut Option<Disk>, keys: &[&str]) {
    let noted = Mutex::new(Some(Noted {
        fresh_drawn: keys
            .iter()
            .map(|lookup_key| lookup_key.to_string())
            .collect(),
        ..Noted::default()
    }));
    save_to(folder, disk, &noted, append_shaders)
        .unwrap()
        .unwrap();
}

#[test]
fn drawn_retry_keeps_complete_lines_and_replaces_only_the_fragment() {
    let scratch = TestDir::new();
    let folder = &scratch.0;
    let file_path = folder.join(DRAWN_FILE);
    let mut disk = None;
    let repeat_result = "a".repeat(32);
    let result = "b".repeat(32);
    let outcome = "c".repeat(32);
    let d = "d".repeat(32);
    save_draws(folder, &mut disk, &[&repeat_result]);

    // One whole line and a prefix made it to disk before the batch failed.
    let mut writer = FailAfter {
        file: OpenOptions::new().append(true).open(&file_path).unwrap(),
        remaining: 33 + 13,
    };
    assert!(
        writer
            .write_all(format!("{result}\n{outcome}\n").as_bytes())
            .is_err()
    );
    drop(writer);
    assert_eq!(fs::metadata(&file_path).unwrap().len(), 33 + 33 + 13);

    // A new draw can arrive before the failed batch is retried.
    save_draws(folder, &mut disk, &[&d, &result, &outcome]);
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        format!("{repeat_result}\n{result}\n{d}\n{outcome}\n")
    );
}

#[test]
fn drawn_restart_keeps_a_full_key_without_a_newline_but_drops_a_short_tail() {
    let scratch = TestDir::new();
    let folder = &scratch.0;
    let file_path = folder.join(DRAWN_FILE);
    let repeat_result = "a".repeat(32);
    let result = "b".repeat(32);
    let outcome = "c".repeat(32);
    for length in [0, 1, 13, 31, 32] {
        fs::write(
            &file_path,
            format!("{repeat_result}\r\n{}", &result[..length]),
        )
        .unwrap();
        save_draws(folder, &mut None, &[&outcome, &result]);
        let expected = if length == 32 {
            format!("{repeat_result}\r\n{result}\n{outcome}\n")
        } else {
            format!("{repeat_result}\r\n{outcome}\n{result}\n")
        };
        assert_eq!(
            fs::read_to_string(&file_path).unwrap(),
            expected,
            "tail of {length} bytes"
        );
    }
}

#[test]
fn drawn_recovery_preserves_unfamiliar_unterminated_records() {
    let scratch = TestDir::new();
    let file_path = scratch.0.join(DRAWN_FILE);
    let lookup_key = "a".repeat(32);
    let following = "c".repeat(32);
    for tail in ["legacy-key", &"b".repeat(33), &format!(" {lookup_key} ")] {
        fs::write(&file_path, tail).unwrap();
        save_draws(&scratch.0, &mut None, &[&following]);
        assert_eq!(
            fs::read_to_string(&file_path).unwrap(),
            format!("{tail}\n{following}\n")
        );
    }
}
