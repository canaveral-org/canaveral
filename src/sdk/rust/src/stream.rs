use crate::Error;
use futures_util::{Stream, StreamExt};
use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll},
};

/// Values that arrive over time. It is a [`Stream`], and [`EventStream::next`]
/// reads it without that trait. On native targets a slow reader slows the
/// sender. In a browser the transport bounds its receive queue. The first
/// error ends the stream, and dropping it closes its connection.
pub struct EventStream<T>(Inner<T>);

#[cfg(not(target_arch = "wasm32"))]
type Inner<T> = Pin<Box<dyn Stream<Item = Result<T, Error>> + Send>>;
#[cfg(target_arch = "wasm32")]
type Inner<T> = Pin<Box<dyn Stream<Item = Result<T, Error>>>>;

impl<T> EventStream<T> {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new(stream: impl Stream<Item = Result<T, Error>> + Send + 'static) -> Self {
        Self(Box::pin(stream))
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn new(stream: impl Stream<Item = Result<T, Error>> + 'static) -> Self {
        Self(Box::pin(stream))
    }

    /// The next value, or `None` after the end. A dropped call loses nothing.
    pub async fn next(&mut self) -> Option<Result<T, Error>> {
        self.0.next().await
    }
}

impl<T> Stream for EventStream<T> {
    type Item = Result<T, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(context)
    }
}

impl<T> fmt::Debug for EventStream<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("EventStream")
    }
}
