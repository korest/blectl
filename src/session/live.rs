use super::{
    Input, KeyMode, ScanError,
    history::{Event, History},
    line::Prompt,
    show, terminal_error,
};
use crate::{
    notification::Subscription,
    prompt::{self, Format},
};
use std::{
    future::Future,
    io::{self, IsTerminal, Write},
};

#[derive(Default)]
pub(super) struct Listener {
    pub row: usize,
    pub format: Format,
    pub subscription: Option<Subscription>,
}

impl Listener {
    // Pin the outstanding request once. A value must never restart a read,
    // reissue a write, or launch a second terminal reader.
    pub async fn during<T>(
        &mut self,
        work: impl Future<Output = T>,
        redraw: Option<&str>,
    ) -> Result<T, ScanError> {
        let Some(stream) = &mut self.subscription else {
            return Ok(work.await);
        };
        tokio::pin!(work);
        loop {
            let bytes = tokio::select! {
                biased;
                value = stream.next_value() => value?,
                result = &mut work => return Ok(result),
            };
            if redraw.is_some() {
                show("\r\x1b[2K")?;
            }
            let mut out = io::stdout().lock();
            let (service, characteristic) = stream.target();
            let (value, _) = prompt::value(
                &bytes,
                self.format,
                service,
                characteristic,
                out.is_terminal(),
            );
            write!(out, "[{}] {value}", self.row)
                .and_then(|()| out.flush())
                .map_err(terminal_error)?;
            if let Some(line) = redraw {
                show(line)?;
            }
        }
    }

    pub async fn line(
        &mut self,
        input: &Input,
        prompt: &str,
        history: &mut History,
        mode: Option<&KeyMode>,
    ) -> Result<Option<String>, ScanError> {
        let Some(mode) = mode else {
            let command = input.line(prompt, Prompt::Command);
            return self.during(command, None).await?;
        };
        let redraw = self.subscription.is_some() && io::stdout().is_terminal();
        let mut line = display_line(prompt, &[], mode.columns);
        show(&line)?;
        loop {
            let key = self.during(input.key(), redraw.then_some(&line)).await??;
            let event = history.push(key);
            match event {
                Event::Pending => continue,
                Event::Eof => {
                    show("\n")?;
                    return Ok(None);
                }
                Event::Submit(command) => {
                    show("\n")?;
                    return Ok(Some(command));
                }
                Event::InvalidUtf8 => {
                    show("\nInvalid UTF-8 input. Enter the command again.\n")?;
                    line = display_line(prompt, &[], mode.columns);
                    show(&line)?;
                }
                Event::Appended
                    if (key.is_ascii_graphic() || key == b' ') && line.len() + 1 < mode.columns =>
                {
                    line.push(char::from(key));
                    show(&line[line.len() - 1..])?;
                }
                Event::Appended | Event::Changed => {
                    // Do not echo a replacement character halfway through a UTF-8 key.
                    if event == Event::Appended
                        && std::str::from_utf8(history.bytes())
                            .is_err_and(|e| e.error_len().is_none())
                    {
                        continue;
                    }
                    let next = display_line(prompt, history.bytes(), mode.columns);
                    if event == Event::Appended
                        && let Some(suffix) = next.strip_prefix(&line)
                    {
                        show(suffix)?;
                    } else {
                        show(&format!("\r\x1b[2K{next}"))?;
                    }
                    line = next;
                }
            }
        }
    }
}

// Clip only the display. Keep quotes, spaces and UTF-8 intact in the command.
fn display_line(prompt: &str, bytes: &[u8], columns: usize) -> String {
    let mut line = prompt.to_owned();
    for c in String::from_utf8_lossy(bytes).chars() {
        if c.is_ascii_graphic() {
            line.push(c);
        } else {
            line.extend(c.escape_debug());
        }
    }
    if line.len() < columns {
        return line;
    }
    let mut start = line.len() - (columns - 4);
    while !line.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &line[start..])
}
