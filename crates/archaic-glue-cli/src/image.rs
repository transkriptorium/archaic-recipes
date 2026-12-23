//! Puts the image of a service together and pushes it, over the registry's own API: a base, this program, the function's, and what the image says of itself. Nothing is run
//! and no Docker is needed. The same program gives the same image, byte for byte.
use crate::compile::hex;
use crate::receipt::Facts;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::time::Duration;

/// The runtime of every glue service: the C library, certificates and a user that is not root.
pub const BASE: &str = "gcr.io/distroless/cc-debian13@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd";
/// The one label in which every service of ours describes itself.
pub const LABEL: &str = "archaic-deploy.service";
/// Distroless' `nonroot`.
const USER: &str = "65532:65532";

/// What the image says of itself. The only place that knows the form of the label.
pub fn description(f: &Facts) -> Value {
    let s = &f.signature;
    json!({
        "schema": 1,
        "name": format!("glue-{}", s.name.replace('_', "-")),
        "version": s.version,
        "title": {"en": s.name, "es": s.name},
        "path": "/run",
        "inputs": s.inputs,
        "optional": s.optional,
        "outputs": s.outputs,
        "health": "/health",
        "memory": {"cpu": {"ram_mib": s.container_mib()}},
        "function": s.name,
        "fingerprint": f.fingerprint,
        "lock": f.lock,
        "compiler": f.compiler,
    })
}

/// The entry of a catalogue for archaic-deploy, which starts such an image only `closed`.
pub fn catalogue(f: &Facts, image: &str) -> String {
    let s = &f.signature;
    let kebab = s.name.replace('_', "-");
    let closed = match s.takes_an_image() {
        true => "image_function",
        false => "function",
    };
    // JSON is YAML too
    let mut function = json!({
        "name": s.name,
        "version": s.version,
        "fingerprint": f.fingerprint,
        "inputs": s.inputs,
        "outputs": s.outputs,
        "params_schema": s.params_schema,
    });
    if !s.optional.is_empty() {
        function["optional"] = json!(s.optional);
    }
    format!(
        "services:\n  glue-{kebab}-{}:\n    image: \"{image}\"\n    gpu_memory_mib: 0\n    replicas: 1\n    closed: {closed}\n    function: {function}\n",
        s.version.replace('.', "-"),
    )
}

#[derive(Debug)]
pub enum PushError {
    /// The registry has this version of the function with other code.
    Taken {
        theirs: String,
    },
    Registry(String),
}

impl std::fmt::Display for PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Taken { theirs } => write!(
                f,
                "this version is published already with other code ({theirs}): give the function a new version"
            ),
            Self::Registry(e) => write!(f, "the registry: {e}"),
        }
    }
}

fn bad(e: impl std::fmt::Display) -> PushError {
    PushError::Registry(e.to_string())
}

fn digest(b: &[u8]) -> String {
    format!("sha256:{}", hex(Sha256::digest(b)))
}

const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";
/// The largest manifest, config or layer that is read.
const ANSWER_MAX: usize = 64 << 20;

/// One repository of one registry.
struct Repo {
    /// `https://<registry>/v2/<repository>/`
    url: Url,
    http: Client,
    auth: Option<(String, String)>,
}

impl Repo {
    fn ask(&self, method: Method, url: Url) -> RequestBuilder {
        let r = self.http.request(method, url);
        match &self.auth {
            Some((user, password)) => r.basic_auth(user, Some(password)),
            None => r,
        }
    }

    fn at(&self, path: &str) -> Result<Url, PushError> {
        self.url.join(path).map_err(bad)
    }

    /// What it answers, `None` when it has no such thing.
    async fn get(&self, path: &str) -> Result<Option<Vec<u8>>, PushError> {
        let r = self
            .ask(Method::GET, self.at(path)?)
            .header(ACCEPT, MANIFESTS);
        let mut r = r.send().await.map_err(bad)?;
        if r.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        want(&r, StatusCode::OK, path)?;
        let mut out = vec![];
        while let Some(c) = r.chunk().await.map_err(bad)? {
            out.extend_from_slice(&c);
            if out.len() > ANSWER_MAX {
                return Err(bad(format!("{path}: too large")));
            }
        }
        Ok(Some(out))
    }

    /// A manifest or a blob by its digest, and exactly that. The base comes from a registry far away, so one broken connection is not the end.
    async fn exact(&self, kind: &str, d: &str) -> Result<Vec<u8>, PushError> {
        for wait in [1, 3] {
            match self.once(kind, d).await {
                Ok(b) => return Ok(b),
                Err(_) => tokio::time::sleep(Duration::from_secs(wait)).await,
            }
        }
        self.once(kind, d).await
    }

    async fn once(&self, kind: &str, d: &str) -> Result<Vec<u8>, PushError> {
        let path = format!("{kind}/{d}");
        let b = self.get(&path).await?;
        let b = b.ok_or_else(|| bad(format!("{path}: not there")))?;
        match digest(&b) == d {
            true => Ok(b),
            false => Err(bad(format!("{path}: it is something else"))),
        }
    }

    /// Uploads a blob, if it is not there. Gives its descriptor.
    async fn put(&self, kind: &str, bytes: Vec<u8>) -> Result<Value, PushError> {
        let (d, size) = (digest(&bytes), bytes.len());
        let there = self.ask(Method::HEAD, self.at(&format!("blobs/{d}"))?);
        if there.send().await.map_err(bad)?.status() != StatusCode::OK {
            let start = self.ask(Method::POST, self.at("blobs/uploads/")?);
            let r = start.send().await.map_err(bad)?;
            want(&r, StatusCode::ACCEPTED, "blobs/uploads/")?;
            let to = r.headers().get(LOCATION).and_then(|l| l.to_str().ok());
            let to = to.ok_or_else(|| bad("it gives no place for a blob"))?;
            let mut to = self.at(to)?;
            // the account goes nowhere else
            if to.origin() != self.url.origin() {
                return Err(bad("it wants a blob sent to another host"));
            }
            to.query_pairs_mut().append_pair("digest", &d);
            let put = self.ask(Method::PUT, to).body(bytes);
            let r = put
                .header(CONTENT_TYPE, "application/octet-stream")
                .send()
                .await;
            want(&r.map_err(bad)?, StatusCode::CREATED, "a blob")?;
        }
        Ok(json!({"mediaType": kind, "digest": d, "size": size}))
    }
}

fn want(r: &Response, status: StatusCode, what: &str) -> Result<(), PushError> {
    match r.status() == status {
        true => Ok(()),
        false => Err(bad(format!("{what}: it answers {}", r.status()))),
    }
}

fn read(json: &[u8]) -> Result<Value, PushError> {
    serde_json::from_slice(json).map_err(bad)
}

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str, PushError> {
    let t = v[k].as_str();
    t.ok_or_else(|| bad(format!("a manifest without `{k}`")))
}

pub struct Registry {
    auth: Option<(String, String)>,
    /// `<registry>/<path>/`: everything pushed is under it.
    prefix: String,
    base: String,
    plain: bool,
    /// This program: it answers in front of the function's.
    glue: Vec<u8>,
}

impl Registry {
    /// `auth`: user and password. `plain`: over http, for a registry on this machine.
    pub fn new(
        prefix: &str,
        base: &str,
        auth: Option<(String, String)>,
        plain: bool,
        glue: Vec<u8>,
    ) -> Result<Self, String> {
        let pinned = base
            .split_once("@sha256:")
            .is_some_and(|(_, d)| d.len() == 64);
        if !pinned {
            return Err(format!("{base} is not pinned by its digest"));
        }
        let r = Self {
            auth,
            prefix: format!("{}/", prefix.trim_end_matches('/')),
            base: base.into(),
            plain,
            glue,
        };
        r.repo(&r.prefix, false).map_err(|e| e.to_string())?;
        Ok(r)
    }

    fn repo(&self, name: &str, public: bool) -> Result<Repo, PushError> {
        let whole = || bad(format!("`{name}` is not <registry>/<path>"));
        let (host, path) = name.split_once('/').ok_or_else(whole)?;
        let own = self.prefix.starts_with(&format!("{host}/"));
        let scheme = if self.plain && own { "http" } else { "https" };
        let url = Url::parse(&format!(
            "{scheme}://{host}/v2/{}/",
            path.trim_end_matches('/')
        ));
        // a public registry may keep its blobs elsewhere; ours is never left with the account in hand
        let follow = match public && !own {
            true => reqwest::redirect::Policy::limited(3),
            false => reqwest::redirect::Policy::none(),
        };
        let http = Client::builder()
            .redirect(follow)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build();
        Ok(Repo {
            url: url.map_err(|_| whole())?,
            http: http.map_err(bad)?,
            auth: self.auth.clone().filter(|_| own),
        })
    }

    /// The manifest of the base for this kind of machine, and its config.
    async fn read_base(&self, from: &Repo) -> Result<(Value, Vec<u8>), PushError> {
        let (_, pin) = self.base.split_once('@').expect("checked in `new`");
        let mut m = read(&from.exact("manifests", pin).await?)?;
        if let Some(all) = m["manifests"].as_array() {
            let arch = match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                a => a,
            };
            let fits = |m: &&Value| {
                let p = &m["platform"];
                p["os"] == "linux" && p["architecture"] == arch
            };
            let one = all.iter().find(fits);
            let one = one.ok_or_else(|| bad(format!("the base has nothing for {arch}")))?;
            m = read(&from.exact("manifests", text(one, "digest")?).await?)?;
        }
        let config = from.exact("blobs", text(&m["config"], "digest")?).await?;
        Ok((m, config))
    }

    /// Pushes `program` as the image of its function and gives `<repository>@sha256:<digest>`. The same function again gives the same.
    pub async fn push(&self, f: &Facts, program: &[u8]) -> Result<String, PushError> {
        let s = &f.signature;
        let name = format!("{}glue-{}", self.prefix, s.name.replace('_', "-"));
        let to = self.repo(&name, false)?;
        let tag = format!("manifests/{}", s.version);
        if let Some(there) = to.get(&tag).await? {
            let config = text(&read(&there)?["config"], "digest").map(String::from);
            let theirs = match config {
                Ok(d) => fingerprint(&to.exact("blobs", &d).await?),
                Err(_) => None,
            };
            let theirs = theirs.unwrap_or_else(|| "it does not say which".into());
            return match theirs == f.fingerprint {
                true => Ok(format!("{name}@{}", digest(&there))),
                false => Err(PushError::Taken { theirs }),
            };
        }
        let from = self.base.split('@').next().unwrap_or_default();
        let from = self.repo(from, true)?;
        let (base, config) = self.read_base(&from).await?;
        let mut layers = vec![];
        for l in base["layers"].as_array().into_iter().flatten() {
            let bytes = from.exact("blobs", text(l, "digest")?).await?;
            layers.push(to.put(text(l, "mediaType")?, bytes).await?);
        }
        let kind = layers.first().and_then(|l| l["mediaType"].as_str());
        let kind = kind
            .ok_or_else(|| bad("the base has no layers"))?
            .to_string();
        let mut unpacked = vec![];
        for (name, bytes) in [("glue", &self.glue[..]), ("svc", program)] {
            let (packed, digest) = layer(name, bytes).map_err(bad)?;
            layers.push(to.put(&kind, packed).await?);
            unpacked.push(digest);
        }
        let config = configured(&config, f, unpacked).map_err(bad)?;
        let config = to.put(text(&base["config"], "mediaType")?, config).await?;
        let kind = base["mediaType"]
            .as_str()
            .unwrap_or("application/vnd.oci.image.manifest.v1+json");
        let manifest =
            json!({"schemaVersion": 2, "mediaType": kind, "config": config, "layers": layers});
        let manifest = serde_json::to_vec(&manifest).map_err(bad)?;
        let d = digest(&manifest);
        let put = to.ask(Method::PUT, to.at(&tag)?).header(CONTENT_TYPE, kind);
        let r = put.body(manifest).send().await.map_err(bad)?;
        want(&r, StatusCode::CREATED, "the manifest")?;
        // read back: what a machine will pull is what was made here
        to.exact("manifests", &d).await?;
        Ok(format!("{name}@{d}"))
    }
}

fn fingerprint(config: &[u8]) -> Option<String> {
    let c: Value = serde_json::from_slice(config).ok()?;
    let label = c["config"]["Labels"][LABEL].as_str()?;
    let d: Value = serde_json::from_str(label).ok()?;
    d["fingerprint"].as_str().map(String::from)
}

/// The layer with one program as `/<name>`, packed, and the digest of what is in it.
fn layer(name: &str, program: &[u8]) -> std::io::Result<(Vec<u8>, String)> {
    let mut h = tar::Header::new_ustar();
    h.set_size(program.len() as u64);
    h.set_mode(0o555);
    h.set_mtime(0);
    h.set_uid(0);
    h.set_gid(0);
    let mut t = tar::Builder::new(vec![]);
    t.append_data(&mut h, name, program)?;
    let tar = t.into_inner()?;
    let unpacked = format!("sha256:{}", hex(Sha256::digest(&tar)));
    // its header has no time and no name
    let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    z.write_all(&tar)?;
    Ok((z.finish()?, unpacked))
}

fn configured(base: &[u8], f: &Facts, unpacked: Vec<String>) -> Result<Vec<u8>, String> {
    let mut c: Value = serde_json::from_slice(base).map_err(|e| format!("the base: {e}"))?;
    let new = unpacked.len();
    let layers = c["rootfs"]["diff_ids"].as_array_mut();
    let layers = layers.ok_or("the base has no layers")?;
    layers.extend(unpacked.into_iter().map(Value::from));
    if let Some(h) = c["history"].as_array_mut() {
        let one = json!({"created": "1970-01-01T00:00:00Z", "created_by": "glue"});
        h.extend(std::iter::repeat_n(one, new));
    }
    c["created"] = "1970-01-01T00:00:00Z".into();
    let config = c["config"]
        .as_object_mut()
        .ok_or("the base has no config")?;
    let mut env = config.get("Env").and_then(Value::as_array).cloned();
    let env = env.get_or_insert_default();
    env.push(format!("GLUE_FINGERPRINT={}", f.fingerprint).into());
    config.insert("Env".into(), env.clone().into());
    config.insert(
        "Entrypoint".into(),
        json!(["/glue", "serve", "--closed", "/svc"]),
    );
    config.remove("Cmd");
    config.insert("User".into(), USER.into());
    config.insert("ExposedPorts".into(), json!({"8000/tcp": {}}));
    config.insert("Labels".into(), json!({LABEL: description(f).to_string()}));
    serde_json::to_vec(&c).map_err(|e| e.to_string())
}
