// A path into tokio::fs.
pub async fn case() {
    let _ = tokio::fs::read("input").await;
}
