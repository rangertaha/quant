//! Pluggable object storage — one backend, many writers.
//!
//! A single `object_store` backend, built from [`StorageConfig`](crate::config),
//! that is shared by **both** the DataFusion query layer (which reads/writes the
//! Parquet catalogue through it) **and** any plugin that needs to put or get
//! arbitrary bytes — web pages, images, model artifacts, exports. One backend,
//! one credential path, namespaced by key prefix. See
//! `docs/planning/data-platform.md`.
//!
//! The default is the local filesystem, so a zero-config run needs no services.
//! S3 and GCS live behind the `aws` / `gcp` build features and are selected at
//! runtime by config.

use std::path::Path;
use std::sync::Arc;

use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use url::Url;

use crate::config::StorageConfig;
use crate::core::{Error, Result};

/// The process-wide object store plus the base URL it is rooted at. Cloned
/// cheaply (`Arc` inside) and handed to DataFusion and to plugins alike.
#[derive(Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    /// e.g. `file:///var/lib/quant/` or `s3://bucket/prefix/`. Used to register
    /// the store on a DataFusion `SessionContext`.
    base_url: Url,
}

impl Storage {
    /// Build the configured backend. `default_local` is the resolved data dir,
    /// used when the local backend omits an explicit path.
    pub fn from_config(cfg: &StorageConfig, default_local: &Path) -> Result<Self> {
        match cfg {
            StorageConfig::Local { path } => {
                let root = path.as_deref().unwrap_or(default_local);
                std::fs::create_dir_all(root)?;
                let store = object_store::local::LocalFileSystem::new_with_prefix(root)
                    .map_err(|e| Error::Other(e.into()))?;
                let base_url = Url::from_directory_path(root).map_err(|_| {
                    Error::Other(anyhow::anyhow!(
                        "data dir is not an absolute path: {}",
                        root.display()
                    ))
                })?;
                Ok(Self {
                    store: Arc::new(store),
                    base_url,
                })
            }

            #[cfg(feature = "aws")]
            StorageConfig::S3 {
                bucket,
                region,
                prefix,
                endpoint,
            } => {
                let mut b = object_store::aws::AmazonS3Builder::from_env().with_bucket_name(bucket);
                if let Some(r) = region {
                    b = b.with_region(r);
                }
                if let Some(e) = endpoint {
                    b = b.with_endpoint(e).with_allow_http(true);
                }
                let store = b.build().map_err(|e| Error::Other(e.into()))?;
                let base_url = object_url("s3", bucket, prefix.as_deref())?;
                Ok(Self {
                    store: Arc::new(store),
                    base_url,
                })
            }
            #[cfg(not(feature = "aws"))]
            StorageConfig::S3 { .. } => Err(Error::Other(anyhow::anyhow!(
                "storage backend = \"s3\" requires building with --features aws"
            ))),

            #[cfg(feature = "gcp")]
            StorageConfig::Gcs { bucket, prefix } => {
                let store = object_store::gcp::GoogleCloudStorageBuilder::from_env()
                    .with_bucket_name(bucket)
                    .build()
                    .map_err(|e| Error::Other(e.into()))?;
                let base_url = object_url("gs", bucket, prefix.as_deref())?;
                Ok(Self {
                    store: Arc::new(store),
                    base_url,
                })
            }
            #[cfg(not(feature = "gcp"))]
            StorageConfig::Gcs { .. } => Err(Error::Other(anyhow::anyhow!(
                "storage backend = \"gcs\" requires building with --features gcp"
            ))),
        }
    }

    /// A local-filesystem store rooted at `dir` — the zero-config default, and a
    /// convenient constructor for wiring/tests without a full config.
    pub fn local(dir: &Path) -> Result<Self> {
        Self::from_config(
            &StorageConfig::Local {
                path: Some(dir.to_path_buf()),
            },
            dir,
        )
    }

    /// The shared object store, for direct use (DataFusion registration, or a
    /// plugin driving the full `ObjectStore` API).
    pub fn store(&self) -> Arc<dyn ObjectStore> {
        Arc::clone(&self.store)
    }

    /// The base URL the store is rooted at (for `register_object_store`).
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Build a `Storage` from an explicit store + base URL — a test seam for the
    /// cloud layout (`s3://bucket/prefix/`) without a real backend or the `aws`
    /// feature. Not on the production path, where `from_config` is the one door.
    #[cfg(test)]
    pub(crate) fn from_parts(store: Arc<dyn ObjectStore>, base_url: Url) -> Self {
        Storage { store, base_url }
    }

    /// Put arbitrary bytes at `key` (a `/`-separated path). Convenience for
    /// plugins storing whatever they need without touching the `object_store`
    /// API directly.
    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let path = object_store::path::Path::from(key);
        self.store
            .put(&path, PutPayload::from_bytes(bytes.into()))
            .await
            .map_err(|e| Error::Other(e.into()))?;
        Ok(())
    }

    /// Get the bytes stored at `key`.
    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let path = object_store::path::Path::from(key);
        let got = self
            .store
            .get(&path)
            .await
            .map_err(|e| Error::Other(e.into()))?;
        let bytes = got.bytes().await.map_err(|e| Error::Other(e.into()))?;
        Ok(bytes.to_vec())
    }
}

/// Build a `scheme://bucket/prefix/` base URL for a cloud backend.
#[cfg(any(feature = "aws", feature = "gcp"))]
fn object_url(scheme: &str, bucket: &str, prefix: Option<&str>) -> Result<Url> {
    let mut s = format!("{scheme}://{bucket}/");
    if let Some(p) = prefix {
        s.push_str(p.trim_matches('/'));
        s.push('/');
    }
    Url::parse(&s).map_err(|e| Error::Other(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_put_get_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = StorageConfig::Local {
            path: Some(dir.path().to_path_buf()),
        };
        let storage = Storage::from_config(&cfg, dir.path()).unwrap();
        storage
            .put("plugins/demo/hello.txt", b"hi".to_vec())
            .await
            .unwrap();
        let got = storage.get("plugins/demo/hello.txt").await.unwrap();
        assert_eq!(got, b"hi");
        assert!(storage.base_url().as_str().starts_with("file://"));
    }

    #[test]
    fn s3_without_feature_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = StorageConfig::S3 {
            bucket: "b".into(),
            region: None,
            prefix: None,
            endpoint: None,
        };
        // Without --features aws this must fail with a helpful message, not panic.
        let err = match Storage::from_config(&cfg, dir.path()) {
            Ok(_) => panic!("expected an error without the aws feature"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("aws"),
            "message names the feature: {err}"
        );
    }
}
