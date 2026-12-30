use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use usenetstreamer_rs::cache::Cache;

#[derive(Default)]
struct Store {
    data: HashMap<String, (String, bool)>,
    ttl: HashMap<String, String>,
}

fn bulk(v: Option<&str>) -> Vec<u8> {
    match v {
        Some(v) => format!("${}\r\n{}\r\n", v.len(), v).into_bytes(),
        None => b"$-1\r\n".to_vec(),
    }
}

fn execute(s: &mut Store, a: &[String], redis_json: bool) -> Vec<u8> {
    let c = a[0].to_ascii_uppercase();
    let k = a.get(1).cloned().unwrap_or_default();
    match c.as_str() {
        "JSON.SET" if redis_json => {
            s.data.insert(k.clone(), (a[3].clone(), true));
            s.ttl.remove(&k);
            b"+OK\r\n".to_vec()
        }
        "JSON.GET" if redis_json => match s.data.get(&k) {
            Some((v, true)) => bulk(Some(&format!("[{v}]"))),
            Some((_, false)) => b"-WRONGTYPE wrong kind of value\r\n".to_vec(),
            None => bulk(None),
        },
        "JSON.SET" | "JSON.GET" => b"-ERR unknown command JSON\r\n".to_vec(),
        "GET" => match s.data.get(&k) {
            Some((v, false)) => bulk(Some(v)),
            Some((_, true)) => b"-WRONGTYPE wrong kind of value\r\n".to_vec(),
            None => bulk(None),
        },
        "SETEX" => {
            s.data.insert(k.clone(), (a[3].clone(), false));
            s.ttl.insert(k, a[2].clone());
            b"+OK\r\n".to_vec()
        }
        "EXPIRE" => {
            if s.data.contains_key(&k) {
                s.ttl.insert(k, a[2].clone());
                b":1\r\n".to_vec()
            } else {
                b":0\r\n".to_vec()
            }
        }
        "PING" => b"+PONG\r\n".to_vec(),
        _ => b"+OK\r\n".to_vec(),
    }
}

async fn server(redis_json: bool) -> (String, Arc<Mutex<Store>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}/0", l.local_addr().unwrap());
    let store = Arc::new(Mutex::new(Store::default()));
    let st = store.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = l.accept().await {
            let st = st.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut r = BufReader::new(r);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let n: usize = line.trim()[1..].parse().unwrap();
                    let mut args = Vec::new();
                    for _ in 0..n {
                        line.clear();
                        r.read_line(&mut line).await.unwrap();
                        let len: usize = line.trim()[1..].parse().unwrap();
                        let mut b = vec![0; len + 2];
                        r.read_exact(&mut b).await.unwrap();
                        b.truncate(len);
                        args.push(String::from_utf8(b).unwrap());
                    }
                    let reply = execute(&mut st.lock().unwrap(), &args, redis_json);
                    if w.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (url, store)
}

async fn verify(redis_json: bool) {
    let (url, store) = server(redis_json).await;
    let writer = Cache::new();
    writer
        .set_json_batch(
            &url,
            &[
                ("a".to_string(), serde_json::json!({"viewPath":"x"})),
                ("b".to_string(), serde_json::json!({"viewPath":""})),
                ("c".to_string(), serde_json::json!({"viewPath":"y"})),
            ],
            120,
        )
        .await;
    writer.set_json(&url, "single", &7, 60).await;
    {
        let mut s = store.lock().unwrap();
        for k in ["a", "b", "c"] {
            assert_eq!(s.data[k].1, redis_json);
            assert_eq!(s.ttl[k], "120");
        }
        assert_eq!(s.ttl["single"], "60");
        s.data.insert("plain".into(), ("hello".into(), false));
    }
    let reader = Cache::new();
    let keys = ["a", "missing", "c", "plain"].map(String::from);
    let v = reader
        .get_json_batch::<serde_json::Value>(&url, &keys)
        .await;
    assert_eq!(v[0], Some(serde_json::json!({"viewPath":"x"})));
    assert_eq!(v[1], None);
    assert_eq!(v[2], Some(serde_json::json!({"viewPath":"y"})));
    assert_eq!(v[3], None);

    let reader = Cache::new();
    let keys = ["a", "plain", "missing", "plain"].map(String::from);
    assert_eq!(
        reader.get_strings(&url, &keys).await,
        vec![
            if redis_json {
                None
            } else {
                Some(r#"{"viewPath":"x"}"#.to_string())
            },
            Some("hello".to_string()),
            None,
            Some("hello".to_string())
        ],
    );
    assert!(reader.get_strings(&url, &[]).await.is_empty());
}

#[tokio::test]
async fn batched_cache_supports_redis_json() {
    verify(true).await;
}

#[tokio::test]
async fn batched_cache_falls_back_to_plain_redis() {
    verify(false).await;
}
