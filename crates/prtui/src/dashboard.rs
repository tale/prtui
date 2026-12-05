use anyhow::{Context, Result, bail};
use prtui_core::{Provider, PullRequestTarget, Repo};
use prtui_tui::renderer::Theme;
use prtui_tui::selector::{self, Effect, Message, Selector};
use prtui_tui::terminal;
use std::sync::Arc;
use std::time::Duration;
use termina::escape::csi::{Csi, Mode as CsiMode};
use termina::event::KeyEventKind;
use termina::{Event, EventStream};
use tokio::sync::mpsc;

pub struct Dashboard<P: Provider> {
    selector: Selector,
    repo: Option<Repo>,
    provider: P,
    tx: mpsc::UnboundedSender<Message>,
    rx: mpsc::UnboundedReceiver<Message>,
    loading: crate::loading::Loader,
}

impl<P: Provider> Dashboard<P> {
    pub fn new(repo: Option<Repo>, provider: P) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            selector: Selector::new(),
            repo,
            provider,
            tx,
            rx,
            loading: crate::loading::Loader::default(),
        }
    }

    pub async fn select(
        &mut self,
        terminal: &mut terminal::AppTerminal,
        events: &mut EventStream,
        theme: &mut Theme,
    ) -> Result<Option<PullRequestTarget>> {
        self.selector.resume();
        let effect = self.selector.refresh();
        self.execute(Some(effect));
        let mut animation = tokio::time::interval(Duration::from_millis(90));
        animation
            .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        while !self.selector.is_done() {
            terminal::render(terminal, |frame| {
                selector::draw(frame, &self.selector, *theme);
            })
            .context("drawing pull request selector")?;

            let metrics = selector::metrics(
                terminal.get_frame().area(),
                &self.selector,
                *theme,
            );

            if let Some((generation, rows)) =
                self.selector.visible_rows(metrics)
            {
                self.loading.visible(self.provider, generation, &rows);
            }

            let event = tokio::select! {
                message = self.loading.next() => {
                    self.selector.receive(message, metrics);
                    continue;
                }

                _ = animation.tick(), if self.selector.is_waiting() => {
                    self.selector.advance_loading();
                    continue;
                }

                message = self.rx.recv() => {
                    let Some(message) = message else {
                        bail!("selector message channel closed");
                    };
                    self.selector.receive(message, metrics);
                    continue;
                }

                event = terminal::next_event(events) => {
                    event
                        .context("terminal event stream closed")?
                        .context("reading terminal event")?
                }
            };

            match event {
                Event::Key(key)
                    if matches!(
                        key.kind,
                        KeyEventKind::Press | KeyEventKind::Repeat
                    ) =>
                {
                    match self.selector.press(key, metrics) {
                        Some(Effect::Theme(schemes)) => {
                            let background = theme.terminal_background;
                            *theme = Theme::new(schemes, background);
                        }
                        Some(Effect::Copy(target)) => {
                            let url = self
                                .provider
                                .pull_request_url(&target.repo, target.number);
                            terminal::copy(terminal, &url)
                                .context("copying to the clipboard")?;
                        }
                        effect => self.execute(effect),
                    }
                }
                Event::Csi(Csi::Mode(CsiMode::ReportTheme(_))) => {
                    terminal::query_background(terminal)
                        .context("querying terminal background")?;
                }
                Event::Osc(_) => {
                    if let Some(background) = terminal::background_color(&event)
                    {
                        *theme = theme.with_background(background);
                    }
                }
                _ => {}
            }
        }

        Ok(self.selector.take_chosen())
    }

    fn execute(&mut self, effect: Option<Effect>) {
        match effect {
            Some(Effect::FetchListing(generation)) => {
                self.loading.refresh(
                    self.provider,
                    self.repo.clone(),
                    generation,
                );
            }
            Some(Effect::FetchOverview(generation, target)) => {
                spawn_overview(
                    target,
                    self.provider,
                    generation,
                    self.tx.clone(),
                );
            }
            Some(Effect::Open(target)) => {
                let url =
                    self.provider.pull_request_url(&target.repo, target.number);
                if let Err(err) = crate::external::open_url(&url) {
                    let _ = self.tx.send(Message::Failed(err.to_string()));
                }
            }
            Some(Effect::Theme(_) | Effect::Copy(_)) => unreachable!(),
            None => {}
        }
    }
}

fn spawn_overview<P: Provider>(
    target: Arc<PullRequestTarget>,
    provider: P,
    generation: u64,
    tx: mpsc::UnboundedSender<Message>,
) {
    tokio::spawn(async move {
        let overview = provider
            .fetch_overview(&target.repo, target.number)
            .await
            .map(Box::new)
            .map_err(|err| err.to_string());
        let _ = tx.send(Message::Overview(generation, target, overview));
    });
}
