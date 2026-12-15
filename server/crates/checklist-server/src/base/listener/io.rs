use super::*;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_idle(context)?;
        let previous = output.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(context, output);
        if matches!(read, Poll::Ready(Ok(()))) && output.filled().len() != previous {
            self.record_activity();
        }
        read
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        input: &[u8],
    ) -> Poll<io::Result<usize>> {
        let write = match self.authorize_write(context, false) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_write(context, input),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        self.record_data_write(context, write, input.len())
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        input: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let write = match self.authorize_write(context, false) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_write_vectored(context, input),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        self.record_data_write(context, write, input.iter().map(|slice| slice.len()).sum())
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flush = match self.authorize_write(context, true) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.stream).poll_flush(context),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        };
        let pending = flush.is_pending();
        self.record_write(context, flush, pending)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}
