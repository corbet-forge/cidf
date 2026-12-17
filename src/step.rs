//! An operation as pure steps: the request it wants sent and how to read the answer, with nothing of the transport in
//! it. A browser or a Cloudflare Worker drives the steps with its own fetch through [`drive`]; the blocking
//! [`crate::http::Client`] is one host among others.
use crate::http::{Http, Request, Response};
use crate::{Error, Result};

/// One operation, ready to send or finished. A step that must speak twice (a probe and then a read, or a listing's
/// pages) chains its requests with [`Step::and_then`].
pub enum Step<T> {
    /// Send the request and hand the answer to the closure, which gives the next step.
    Send(Request, Box<dyn FnOnce(Response) -> Result<Step<T>> + Send>),
    /// The operation's result (or its error); nothing is sent.
    Done(Result<T>),
}

impl<T: 'static> Step<T> {
    /// Send `request`, then continue with what `then` makes of the answer.
    pub fn send(
        request: Request,
        then: impl FnOnce(Response) -> Result<Step<T>> + Send + 'static,
    ) -> Self {
        Step::Send(request, Box::new(then))
    }

    /// The finished operation with `value`.
    pub fn done(value: T) -> Self {
        Step::Done(Ok(value))
    }

    /// The finished operation with `error`.
    pub fn fail(error: Error) -> Self {
        Step::Done(Err(error))
    }

    /// Transform the final value; an error stays as it is.
    pub fn map<U>(self, f: impl FnOnce(T) -> U + Send + 'static) -> Step<U> {
        match self {
            Step::Send(request, then) => {
                Step::Send(request, Box::new(move |answer| Ok(then(answer)?.map(f))))
            }
            Step::Done(Ok(value)) => Step::Done(Ok(f(value))),
            Step::Done(Err(error)) => Step::Done(Err(error)),
        }
    }

    /// Continue with another step after this one finishes; an error ends the chain.
    pub fn and_then<U>(self, f: impl FnOnce(T) -> Step<U> + Send + 'static) -> Step<U> {
        match self {
            Step::Send(request, then) => Step::Send(
                request,
                Box::new(move |answer| Ok(then(answer)?.and_then(f))),
            ),
            Step::Done(Ok(value)) => f(value),
            Step::Done(Err(error)) => Step::Done(Err(error)),
        }
    }
}

/// Drive `step` to its end: send each request with `http`, hand the answer back to the step, and return the final
/// result. A transport error from `http.send` ends the loop with that error.
pub fn drive<T>(http: &dyn Http, mut step: Step<T>) -> Result<T> {
    loop {
        match step {
            Step::Done(result) => return result,
            Step::Send(request, then) => {
                let answer = http.send(&request)?;
                step = then(answer)?;
            }
        }
    }
}
