use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use image::{Rgb, RgbImage};
use serde_json::Value;

const KEEP: &str = r#"{"decision":"keep"}"#;

fn command(operation: &str, root: &Path, state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_photo-manager"));
    command
        .arg(operation)
        .arg(root)
        .arg("--state-dir")
        .arg(state)
        .env_remove("PHOTO_MANAGER_MODEL");
    command
}

fn run(command: &mut Command) -> Output {
    let output = command.output().expect("CLI command");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read JSON record")).expect("parse JSON record")
}

fn scene(path: &Path, brightness: u8) {
    RgbImage::from_fn(320, 210, |x, y| {
        let light = ((x * 3 + y / 4) % 55) as u8;
        if (50..245).contains(&x) && (40..160).contains(&y) {
            Rgb([140 + light + brightness, 78 + light, 30 + light])
        } else {
            Rgb([37 + light, 33 + light, 19 + light])
        }
    })
    .save(path)
    .expect("write scene fixture");
}

struct ReviewServer {
    child: Child,
    host: String,
    base: String,
}

impl ReviewServer {
    fn start(root: &Path, state: &Path) -> Self {
        let mut child = command("review", root, state)
            .arg("--no-open")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start review server");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .expect("read local review URL");
        let (host, base) = line
            .trim()
            .strip_prefix("Review URL: http://")
            .and_then(|url| url.split_once('/'))
            .expect("review server reported its address");
        Self {
            child,
            host: host.to_owned(),
            base: format!("/{base}"),
        }
    }

    fn request(&self, method: &str, path: &str, body: &str) -> (u16, Vec<u8>) {
        self.request_as(&self.host, method, path, body)
    }

    fn request_as(&self, host: &str, method: &str, path: &str, body: &str) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(&self.host).expect("connect review HTTP server");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            stream,
            "{method} {}{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.base,
            body.len()
        )
        .expect("send HTTP request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .expect("read HTTP response");
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&response[..split]).unwrap();
        let status = headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, response[split + 4..].to_vec())
    }
}

impl Drop for ReviewServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn scan_compare_save_export_and_rescan() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("拍摄计划");
    let state = workspace.path().join("records");
    fs::create_dir_all(root.join("另一组")).unwrap();
    let original = "=冬日,IMG_20261129_103001.jpg";
    scene(&root.join(original), 0);
    scene(&root.join("IMG_20261129_103002.jpg"), 5);
    fs::copy(root.join(original), root.join("远期副本.jpg")).unwrap();
    RgbImage::from_pixel(320, 210, Rgb([0, 50, 245]))
        .save(root.join("IMG_20261129_103003.png"))
        .unwrap();
    fs::write(root.join("bad.JPG"), b"not a valid jpeg").unwrap();
    scene(&root.join("另一组/extra.jpg"), 0);

    run(&mut command("scan", &root, &state));
    let catalog = read_json(&state.join("catalog.json"));
    assert_eq!(catalog["plan"], "拍摄计划");
    assert_eq!(catalog["photos"].as_array().unwrap().len(), 4);
    assert_eq!(catalog["issues"][0]["path"], "bad.JPG");
    let photos = catalog["photos"].as_array().unwrap();
    let photo = photos
        .iter()
        .find(|photo| photo["path"] == original)
        .unwrap();
    let id = photo["id"].as_str().unwrap();
    assert_eq!(photo["metadata"]["captured_at"]["source"], "filename");
    let group = catalog["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["reference_id"] == id)
        .unwrap();
    assert_eq!(group["members"].as_array().unwrap().len(), 3);

    let server = ReviewServer::start(&root, &state);
    assert_eq!(server.request("GET", "", "").0, 200);
    assert_eq!(server.request_as("outside.example", "GET", "", "").0, 403);
    let thumb = server.request("GET", &format!("media/{id}/thumb"), "");
    assert_eq!(thumb.0, 200);
    assert!(thumb.1.starts_with(&[0xff, 0xd8]));
    let original_response = server.request("GET", &format!("media/{id}/original"), "");
    assert_eq!(original_response.1, fs::read(root.join(original)).unwrap());
    assert_eq!(
        server.request("PUT", &format!("api/decision/{id}"), KEEP).0,
        200
    );
    let review = read_json(&state.join("review.json"));
    assert_eq!(review["decisions"][original]["decision"], "keep");
    let offline_plan = workspace.path().join("未挂载的共享");
    let csv = run(command("export", &offline_plan, &state).args(["--decision", "keep"]));
    let mut reader = csv::Reader::from_reader(csv.stdout.as_slice());
    let rows = reader.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(&rows[0][0], format!("./{original}"));
    assert_eq!(&rows[0][1], "keep");
    let json = server.request("GET", "api/export/json?decision=keep", "");
    assert_eq!(json.0, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&json.1).unwrap()["photos"][0]["path"],
        original
    );

    let rescan = run(&mut command("scan", &root, &state));
    assert!(String::from_utf8_lossy(&rescan.stderr).contains("4 reused"));
    scene(&root.join(original), 20);
    assert_eq!(
        server.request("PUT", &format!("api/decision/{id}"), KEEP).0,
        409
    );
    drop(server);
    run(command("scan", &root, &state).arg("--recursive"));
    let updated = read_json(&state.join("catalog.json"));
    assert!(
        updated["photos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|photo| photo["path"] == "另一组/extra.jpg")
    );
    let exported =
        run(command("export", &root, &state).args(["--decision", "keep", "--format", "json"]));
    let exported: Value = serde_json::from_slice(&exported.stdout).unwrap();
    assert_eq!(exported["photos"].as_array().unwrap().len(), 0);
}

#[test]
fn reads_exif_capture_time_and_applies_portrait_orientation() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("portraits");
    let state = folder.path().join("records");
    fs::create_dir(&root).unwrap();
    let file = root.join("portrait.jpg");
    scene(&file, 0);
    let original = fs::read(&file).unwrap();

    let mut tiff = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    let entry = |table: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
        table.extend(tag.to_le_bytes());
        table.extend(kind.to_le_bytes());
        table.extend(count.to_le_bytes());
        table.extend(value.to_le_bytes());
    };
    tiff.extend(2_u16.to_le_bytes());
    entry(&mut tiff, 0x0112, 3, 1, 6);
    entry(&mut tiff, 0x8769, 4, 1, 38);
    tiff.extend(0_u32.to_le_bytes());
    tiff.extend(2_u16.to_le_bytes());
    entry(&mut tiff, 0x9003, 2, 20, 68);
    entry(&mut tiff, 0x9011, 2, 7, 88);
    tiff.extend(0_u32.to_le_bytes());
    tiff.extend(b"2026:11:29 10:30:00\0");
    tiff.extend(b"+08:00\0");

    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
    jpeg.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
    jpeg.extend(b"Exif\0\0");
    jpeg.extend(tiff);
    jpeg.extend(&original[2..]);
    fs::write(file, jpeg).unwrap();

    run(&mut command("scan", &root, &state));
    let catalog = read_json(&state.join("catalog.json"));
    let photo = &catalog["photos"][0];
    assert_eq!(photo["width"], 210);
    assert_eq!(photo["height"], 320);
    let timestamp = &photo["metadata"]["captured_at"];
    assert_eq!(timestamp["source"], "exif");
    assert_eq!(timestamp["value"], "2026-11-29T10:30:00+08:00");

    let server = ReviewServer::start(&root, &state);
    let id = photo["id"].as_str().unwrap();
    let (status, preview) = server.request("GET", &format!("media/{id}/preview"), "");
    assert_eq!(status, 200);
    let preview = image::load_from_memory(&preview).unwrap();
    assert_eq!((preview.width(), preview.height()), (210, 320));
}

#[test]
fn scene_ranking_resumes_and_exports_a_strict_order() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("shoot");
    let state = folder.path().join("records");
    fs::create_dir(&root).unwrap();
    let first = root.join("IMG_20261129_150001.jpg");
    scene(&first, 0);
    for number in 2..=5 {
        fs::copy(
            &first,
            root.join(format!("IMG_20261129_1500{number:02}.jpg")),
        )
        .unwrap();
    }
    run(&mut command("scan", &root, &state));
    let catalog = read_json(&state.join("catalog.json"));
    let group = &catalog["groups"][0];
    let members = group["members"].as_array().unwrap();
    assert_eq!(members.len(), 5);
    let preferred: Vec<_> = [3, 0, 4, 1, 2]
        .into_iter()
        .map(|index| members[index]["photo_id"].as_str().unwrap())
        .collect();
    let endpoint = format!("api/ranking/{}", group["id"].as_str().unwrap());

    let get = |server: &ReviewServer| {
        let (status, body) = server.request("GET", &endpoint, "");
        assert_eq!(status, 200);
        serde_json::from_slice::<Value>(&body).unwrap()
    };
    let vote_for = |ranking: &Value| {
        let left = ranking["pair"]["left"].as_str().unwrap();
        let right = ranking["pair"]["right"].as_str().unwrap();
        let winner = preferred
            .iter()
            .find(|&&id| id == left || id == right)
            .unwrap();
        serde_json::json!({
            "action": "compare", "revision": ranking["revision"], "left": left,
            "right": right, "winner": winner,
        })
        .to_string()
    };
    let finish = |server: &ReviewServer| {
        for _ in 0..=7 {
            let ranking = get(server);
            if ranking["pair"].is_null() {
                return ranking;
            }
            assert_eq!(server.request("PUT", &endpoint, &vote_for(&ranking)).0, 200);
        }
        panic!("five photos must finish in seven comparisons");
    };

    let server = ReviewServer::start(&root, &state);
    let vote = vote_for(&get(&server));
    assert_eq!(server.request("PUT", &endpoint, &vote).0, 200);
    assert_eq!(server.request("PUT", &endpoint, &vote).0, 412);
    let saved = get(&server);
    drop(server);

    let server = ReviewServer::start(&root, &state);
    assert_eq!(get(&server), saved);
    let completed = finish(&server);
    assert_eq!(completed["order"], serde_json::json!(preferred));
    let undo = serde_json::json!({"action": "undo", "revision": completed["revision"]}).to_string();
    assert_eq!(server.request("PUT", &endpoint, &undo).0, 200);
    assert!(!get(&server)["pair"].is_null());
    assert_eq!(finish(&server)["order"], completed["order"]);

    let rejected = preferred[1];
    let decision_endpoint = format!("api/decision/{rejected}");
    assert_eq!(
        server
            .request("PUT", &decision_endpoint, r#"{"decision":"reject"}"#)
            .0,
        200
    );
    let survivors = get(&server);
    assert!(
        survivors["pair"].is_null(),
        "rejection must preserve transitive order"
    );
    let expected: Vec<_> = preferred
        .iter()
        .copied()
        .filter(|&id| id != rejected)
        .collect();
    assert_eq!(survivors["order"], serde_json::json!(expected));
    let (status, body) = server.request("GET", "api/export/json", "");
    assert_eq!(status, 200);
    let exported = serde_json::from_slice::<Value>(&body).unwrap();
    let photos = catalog["photos"].as_array().unwrap();
    for row in exported["photos"].as_array().unwrap() {
        let photo = photos
            .iter()
            .find(|photo| photo["path"] == row["path"])
            .unwrap();
        let id = photo["id"].as_str().unwrap();
        let rank = expected
            .iter()
            .position(|&candidate| candidate == id)
            .map(|index| index + 1);
        assert_eq!(row["scene_rank"], serde_json::json!(rank));
        assert_eq!(
            row["decision"],
            if id == rejected { "reject" } else { "pending" }
        );
    }
    assert_eq!(
        server
            .request("PUT", &decision_endpoint, r#"{"decision":"pending"}"#)
            .0,
        200
    );
    assert_eq!(get(&server)["order"], completed["order"]);
}

fn mcp(root: &Path, state: &Path, write: bool, calls: Vec<(&str, Value)>) -> Vec<Value> {
    let mut cmd = command("mcp", root, state);
    if write {
        cmd.arg("--allow-write");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (id, (method, params)) in calls.into_iter().enumerate() {
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()["result"].clone())
        .collect()
}

#[test]
fn agent_and_library_share_star_ratings_with_move_and_export_support() {
    use serde_json::json;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("照片库");
    let state = folder.path().join("index");
    fs::create_dir_all(root.join("旅行")).unwrap();
    let first = root.join("旅行/照片.jpg");
    scene(&first, 0);
    scene(&root.join("other.jpg"), 9);
    run(command("scan", &root, &state).arg("--recursive"));
    let db = rusqlite::Connection::open(state.join("library.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM files", [], |r| r.get::<_, usize>(0))
            .unwrap(),
        2
    );
    let catalog = read_json(&state.join("catalog.json"));
    let p = &catalog["photos"][1];
    let rate = json!({"name":"rate_photo","arguments":{"id":p["id"],"content_blake3":p["content_blake3"],"stars":4}});
    let responses = mcp(
        &root,
        &state,
        false,
        vec![
            ("initialize", json!({"protocolVersion":"2025-03-26"})),
            ("tools/list", json!({})),
            ("tools/call", rate.clone()),
            (
                "tools/call",
                json!({"name":"get_preview","arguments":{"id":p["id"]}}),
            ),
        ],
    );
    assert_eq!(responses[0]["protocolVersion"], "2025-03-26");
    assert_eq!(responses[1]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(responses[2]["isError"], true);
    assert!(
        responses[3]["content"][0]["data"]
            .as_str()
            .unwrap()
            .starts_with("/9j/")
    );
    let mut stale = rate.clone();
    stale["arguments"]["content_blake3"] = json!("wrong");
    let responses = mcp(
        &root,
        &state,
        true,
        vec![
            ("tools/call", stale),
            ("tools/call", rate),
            (
                "tools/call",
                json!({"name":"set_decision","arguments":{"id":p["id"],"content_blake3":p["content_blake3"],"decision":"keep"}}),
            ),
            (
                "tools/call",
                json!({"name":"search_photos","arguments":{"q":"旅行","decision":"keep","min_stars":4}}),
            ),
        ],
    );
    assert_eq!(responses[0]["isError"], true);
    let found: Value =
        serde_json::from_str(responses[3]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(found["total"], 1);
    assert_eq!(found["photos"][0]["stars"], 4);
    let other = root.join("moved.jpg");
    fs::rename(first, &other).unwrap();
    run(command("scan", &root, &state).arg("--recursive"));
    let paths = run(command("export", &root, &state).args([
        "--min-stars",
        "4",
        "--decision",
        "keep",
        "--format",
        "paths",
    ]));
    assert_eq!(paths.stdout, b"moved.jpg\n");
    let out = folder.path().join("selection");
    run(command("copy", &root, &state)
        .args(["--min-stars", "4", "--output"])
        .arg(&out));
    assert_eq!(
        fs::read(&other).unwrap(),
        fs::read(out.join("moved.jpg")).unwrap()
    );
    assert!(!out.join("other.jpg").exists());
    let server = ReviewServer::start(&root, &state);
    let id = read_json(&state.join("catalog.json"))["photos"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        server
            .request("PUT", &format!("api/stars/{id}"), r#"{"stars":6}"#)
            .0,
        400
    );
    assert_eq!(
        server
            .request("PUT", &format!("api/stars/{id}"), r#"{"stars":5}"#)
            .0,
        204
    );
    assert_eq!(
        server
            .request("GET", "api/export/paths?min_stars=5&unique=true", "")
            .1,
        b"moved.jpg\n"
    );
    drop(server);
    scene(&other, 22);
    run(command("scan", &root, &state).arg("--rebuild"));
    assert!(
        run(command("export", &root, &state).args(["--min-stars", "1", "--format", "paths"]))
            .stdout
            .is_empty()
    );
}

#[test]
fn exact_dedupe_is_reversible_and_purge_checks_the_keeper_again() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("photos");
    let state = folder.path().join("db");
    fs::create_dir_all(root.join("nested")).unwrap();
    let keeper = root.join("a.jpg");
    let duplicate = root.join("nested/b.jpg");
    scene(&keeper, 0);
    scene(&root.join("similar.jpg"), 2);
    fs::copy(&keeper, &duplicate).unwrap();
    run(command("scan", &root, &state).arg("--recursive"));
    let dedupe = |action: &str, confirm: bool| {
        let mut cmd = command("dedupe", &root, &state);
        cmd.args(["--action", action]);
        if confirm {
            cmd.arg("--confirm-delete");
        }
        cmd.output().unwrap()
    };
    let report: Value = serde_json::from_slice(&dedupe("report", false).stdout).unwrap();
    assert_eq!(report["duplicates"].as_array().unwrap().len(), 1);
    assert_eq!(report["duplicates"][0]["keep"], "a.jpg");
    assert!(duplicate.exists());
    let before = fs::read(&keeper).unwrap();
    assert!(dedupe("quarantine", false).status.success());
    assert!(!duplicate.exists());
    assert_eq!(
        read_json(&state.join("catalog.json"))["photos"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::write(&duplicate, b"unrelated").unwrap();
    assert!(!dedupe("restore", false).status.success());
    assert_eq!(fs::read(&duplicate).unwrap(), b"unrelated");
    fs::remove_file(&duplicate).unwrap();
    assert!(dedupe("restore", false).status.success());
    assert_eq!(fs::read(&duplicate).unwrap(), before);
    assert!(dedupe("quarantine", false).status.success());
    assert!(!dedupe("purge", false).status.success());
    fs::write(&keeper, b"changed").unwrap();
    assert!(!dedupe("purge", true).status.success());
    fs::write(&keeper, &before).unwrap();
    assert!(dedupe("purge", true).status.success());
    assert_eq!(fs::read(&keeper).unwrap(), before);
    assert!(root.join("similar.jpg").is_file());
    assert!(
        fs::read_dir(root.join(".photo-manager-quarantine"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn desktop_groups_exact_copies_and_carries_ranking_across_quarantine() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("family");
    fs::create_dir_all(root.join("trip")).unwrap();
    // The first path sorts before the nested copy and is the original anchor.
    scene(&root.join("a.jpg"), 0);
    scene(&root.join("b.jpg"), 2);
    fs::copy(root.join("a.jpg"), root.join("trip/copy.jpg")).unwrap();
    let local = |operation: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_photo-manager"));
        cmd.arg(operation)
            .arg(&root)
            .arg("--local")
            .env("LOCALAPPDATA", folder.path())
            .env("HOME", folder.path())
            .env("XDG_DATA_HOME", folder.path())
            .env_remove("PHOTO_MANAGER_MODEL");
        cmd
    };
    run(&mut local("scan"));
    let index = walkdir::WalkDir::new(folder.path())
        .into_iter()
        .flatten()
        .find(|entry| entry.file_name() == "catalog.json")
        .unwrap()
        .into_path();
    let state = index.parent().unwrap();
    let catalog = read_json(&index);
    assert_eq!(catalog["photos"].as_array().unwrap().len(), 3);
    let server = ReviewServer::start(&root, state);
    let copy_id = catalog["photos"][2]["id"].as_str().unwrap();
    assert_eq!(
        server
            .request("PUT", &format!("api/decision/{copy_id}"), KEEP)
            .0,
        200
    );
    let endpoint = format!(
        "api/ranking/{}",
        catalog["groups"][0]["id"].as_str().unwrap()
    );
    let ranking: Value = serde_json::from_slice(&server.request("GET", &endpoint, "").1).unwrap();
    assert_eq!(ranking["total"], 2);
    let vote = serde_json::json!({
        "action":"compare","revision":ranking["revision"],"left":ranking["pair"]["left"],
        "right":ranking["pair"]["right"],"winner":catalog["photos"][0]["id"]
    });
    assert_eq!(server.request("PUT", &endpoint, &vote.to_string()).0, 200);
    drop(server);
    let winners = || run(local("export").args(["--top", "1", "--unique", "--format", "json"]));
    let before: Value = serde_json::from_slice(&winners().stdout).unwrap();
    assert_eq!(before["photos"].as_array().unwrap().len(), 1);
    assert_eq!(before["photos"][0]["scene_score"], 100);
    run(local("dedupe").args(["--action", "quarantine"]));
    assert!(!root.join("a.jpg").exists());
    let after: Value = serde_json::from_slice(&winners().stdout).unwrap();
    assert_eq!(after["photos"][0]["path"], "trip/copy.jpg");
    assert_eq!(after["photos"][0]["scene_score"], 100);
}
