//! Task-scoped responses. Unrecorded requests inside a fixture must fail closed.
use super::*;
use std::{sync::atomic::AtomicU64, time::Duration};

pub(crate) struct Replies {
    pub(crate) bytes: HashMap<String, Arc<Vec<u8>>>,
    pub(crate) n: AtomicU64,
    pub(crate) total: AtomicU64,
    pub(crate) delay: Duration,
}
tokio::task_local! {pub(crate) static FIXTURE:Replies;}

pub(crate) async fn with_responses<T>(
    bytes: HashMap<String, Arc<Vec<u8>>>,
    operation: impl Future<Output = T>,
) -> (T, u64) {
    let replies = Replies {
        bytes,
        n: 0.into(),
        total: 0.into(),
        delay: Duration::ZERO,
    };
    FIXTURE
        .scope(replies, async {
            let value = operation.await;
            (value, FIXTURE.with(|r| r.n.load(Ordering::Relaxed)))
        })
        .await
}

pub(crate) async fn response(url: &str) -> Result<Option<Arc<Vec<u8>>>> {
    let key = url.split('?').next().unwrap_or(url);
    #[cfg(all(reference_qa, matrix_qa))]
    if let Some(result) = crate::replay::matrix::intercept(key) {
        return result;
    }
    let Ok((bytes, delay)) = FIXTURE.try_with(|r| (r.bytes.get(key).cloned(), r.delay)) else {
        return Ok(None);
    };
    let bytes = bytes.with_context(|| format!("Запрос вне записи {key}"))?;
    tokio::time::sleep(delay).await;
    FIXTURE.with(|r| {
        r.n.fetch_add(1, Ordering::Relaxed);
        r.total.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    });
    Ok(Some(bytes))
}

pub(crate) async fn recorded_or(
    url: &str,
    request: impl Future<Output = Result<Vec<u8>>>,
) -> Result<Vec<u8>> {
    match response(url).await? {
        Some(data) => Ok(Arc::unwrap_or_clone(data)),
        None => request.await,
    }
}
