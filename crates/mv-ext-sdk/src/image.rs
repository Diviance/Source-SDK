//! Image streaming helpers for `GetImage`.

use bytes::Bytes;
use futures::Stream;
use mv_ext_proto::v2;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

pub const MAX_IMAGE_CHUNK: usize = 256 * 1024;

pub type ImageBoxStream =
    Pin<Box<dyn Stream<Item = Result<v2::ImageStreamFrame, Status>> + Send + 'static>>;

pub type ImageFrameSender = mpsc::Sender<Result<v2::ImageStreamFrame, Status>>;

fn metadata_frame(meta: v2::ImageMetadata) -> v2::ImageStreamFrame {
    v2::ImageStreamFrame {
        payload: Some(v2::image_stream_frame::Payload::Metadata(meta)),
    }
}

/// Metadata frame followed by `MAX_IMAGE_CHUNK`-sized data frames.
pub fn stream_image_bytes(meta: v2::ImageMetadata, data: impl Into<Bytes>) -> ImageBoxStream {
    let data: Bytes = data.into();
    let mut frames = vec![Ok(metadata_frame(meta))];
    let mut offset = 0;
    while offset < data.len() {
        let end = (offset + MAX_IMAGE_CHUNK).min(data.len());
        frames.push(Ok(v2::ImageStreamFrame {
            payload: Some(v2::image_stream_frame::Payload::Data(
                data.slice(offset..end).to_vec(),
            )),
        }));
        offset = end;
    }
    Box::pin(futures::stream::iter(frames))
}

/// Channel-backed stream for producers that fetch the image incrementally.
pub fn image_stream_channel(capacity: usize) -> (ImageFrameSender, ImageBoxStream) {
    let (tx, rx) = mpsc::channel(capacity.max(1));
    (tx, Box::pin(ReceiverStream::new(rx)))
}

/// Sends the leading metadata frame on an [`ImageFrameSender`]; returns `false` if cancelled.
pub async fn send_metadata(tx: &ImageFrameSender, meta: v2::ImageMetadata) -> bool {
    tx.send(Ok(metadata_frame(meta))).await.is_ok()
}

/// Sends one data frame; returns `false` if the consumer hung up.
pub async fn send_data(tx: &ImageFrameSender, data: Vec<u8>) -> bool {
    tx.send(Ok(v2::ImageStreamFrame {
        payload: Some(v2::image_stream_frame::Payload::Data(data)),
    }))
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn chunks_large_payloads() {
        let data = vec![7u8; MAX_IMAGE_CHUNK * 2 + 10];
        let frames: Vec<_> = stream_image_bytes(v2::ImageMetadata::default(), data.clone())
            .collect()
            .await;
        assert_eq!(frames.len(), 4);
        let mut total = 0;
        for f in frames.into_iter().skip(1) {
            if let Some(v2::image_stream_frame::Payload::Data(d)) = f.unwrap().payload {
                assert!(d.len() <= MAX_IMAGE_CHUNK);
                total += d.len();
            }
        }
        assert_eq!(total, data.len());
    }
}
