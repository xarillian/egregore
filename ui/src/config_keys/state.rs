//! What the window knows of the keys, and what the operator has open.
use super::{
    desk::{self, Done, Order, Read, Update},
    request::{Answer, UnlockRequest},
    undo::UndoBar,
    widgets, words,
};
use crate::{daemon, model::now_ms};
use egregore_client::{KeyPage, PasswordManager, Unlocking};
use gpui::*;
use gpui_base::input::{InputEvent, InputState};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// The box that a key is typed or pasted in.
pub(super) struct KeyForm {
    pub(super) name: String,
    pub(super) typed: Entity<InputState>,
    _enter: Subscription,
}

/// Who asks to unlock a password manager.
#[derive(Clone, Copy, PartialEq)]
enum Asker {
    /// The daemon, whose start waits for the answer.
    Startup,
    /// The operator, who pressed Unlock or saved a reference.
    Page,
}

struct Asked {
    by: Asker,
    manager: PasswordManager,
    view: Entity<UnlockRequest>,
    _answers: Subscription,
}

struct Undoable {
    id: u64,
    bar: Entity<UndoBar>,
    _pressed: Subscription,
    _until: Task<()>,
}

pub(crate) struct ConfigKeys {
    orders: Option<UnboundedSender<Order>>,
    pub(super) read: Read,
    pub(super) form: Option<KeyForm>,
    /// The key whose last change failed, and why.
    pub(super) refused: Option<(String, String)>,
    /// Whether the daemon works on an order. It takes one at a time.
    pub(super) is_changing: bool,
    asked: Option<Asked>,
    undoable: Option<Undoable>,
    _updates: Option<Task<()>>,
}

impl ConfigKeys {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let started = desk::start().inspect_err(|error| tracing::warn!("the keys cannot be read: {error}")).ok();
        let (orders, updates) = started.unzip();
        let follow = updates.map(|updates| {
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(update) = updates.recv().await {
                    if this.update_in(cx, |this, window, cx| this.take(update, window, cx)).is_err() {
                        break;
                    }
                }
            })
        });
        Self {
            orders,
            read: Err(desk::not_running()),
            form: None,
            refused: None,
            is_changing: false,
            asked: None,
            undoable: None,
            _updates: follow,
        }
    }

    /// Whether a project needs a key that is missing or locked. False while no daemon runs.
    pub(crate) fn needs_key(&self) -> bool {
        self.read.as_ref().is_ok_and(|page| page.rows.iter().any(|row| row.state.is_wanting()))
    }

    /// Whether the request to unlock a password manager covers the window.
    pub(crate) fn asks(&self) -> bool {
        self.asked.is_some()
    }

    /// Returns what goes over the whole window: the undo bar, and the request above everything.
    pub(crate) fn layers(&self) -> Vec<AnyElement> {
        let undo = self.undoable.iter().map(|undoable| undoable.bar.clone().into_any_element());
        // A menu that a mod left open is drawn after the tree, so the request has to go after that.
        let above = usize::MAX;
        let request =
            self.asked.iter().map(|asked| deferred(asked.view.clone()).with_priority(above).into_any_element());
        undo.chain(request).collect()
    }

    fn take(&mut self, Update { read, done }: Update, window: &mut Window, cx: &mut Context<Self>) {
        self.read = read;
        if let Some(done) = done {
            self.is_changing = false;
            self.finish(done, window, cx);
        }
        if self.tells_what_is_locked() {
            self.follow_startup(window, cx);
            self.follow_locked(cx);
        }
        self.follow_change(cx);
        cx.notify();
    }

    /// Whether the last read says what is locked. One that failed while a daemon runs does not, so the request stays.
    fn tells_what_is_locked(&self) -> bool {
        self.read.as_ref().err().is_none_or(|failure| failure.reason() == daemon::NOT_RUNNING)
    }

    fn finish(&mut self, done: Done, window: &mut Window, cx: &mut Context<Self>) {
        match done {
            Done::Saved(name) => {
                self.form = None;
                self.refused = None;
                if let Some(manager) = self.locked_in(&name) {
                    self.ask(Asker::Page, manager, window, cx);
                }
            }
            Done::Changed => self.refused = None,
            Done::Refused { name, reason } => self.refused = Some((name, reason)),
            Done::Skipped | Done::Unlock(Unlocking::Unlocked) => self.asked = None,
            Done::Unlock(Unlocking::Refused) => self.ask_again(None, window, cx),
            Done::Unlock(Unlocking::Failed(reason)) => self.ask_again(Some(reason), window, cx),
        }
    }

    fn locked_in(&self, name: &str) -> Option<PasswordManager> {
        let rows = &self.read.as_ref().ok()?.rows;
        rows.iter().find(|row| row.name == name).and_then(words::locked_in)
    }

    // The request ------------------------------------------------------------------------------------------------------

    fn ask(&mut self, by: Asker, manager: PasswordManager, window: &mut Window, cx: &mut Context<Self>) {
        let polls = by == Asker::Page && daemon::is_polling();
        let view = cx.new(|cx| UnlockRequest::new(manager, polls, window, cx));
        let answers = cx.subscribe(&view, |this, _, answer: &Answer, cx| this.answer(answer, cx));
        self.asked = Some(Asked { by, manager, view, _answers: answers });
    }

    /// Asks for `manager` from its button in the page.
    pub(super) fn unlock(&mut self, manager: PasswordManager, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.ask(Asker::Page, manager, window, cx);
        self.follow_locked(cx);
        cx.notify();
    }

    fn ask_again(&mut self, failure: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(asked) = &self.asked {
            asked.view.update(cx, |request, cx| request.ask_again(failure, window, cx));
        }
    }

    fn answer(&mut self, answer: &Answer, cx: &mut Context<Self>) {
        let Some(asked) = &self.asked else { return };
        let manager = asked.manager;
        match (answer, asked.by) {
            (Answer::Unlock, _) => {
                let typed = asked.view.read(cx).typed(cx);
                self.order(Order::Unlock { manager, typed });
            }
            (Answer::Skip, Asker::Startup) => {
                self.order(Order::Skip { manager });
                // While its reads fail, the daemon cannot say that the request ended.
                if self.read.is_err() {
                    self.asked = None;
                }
            }
            (Answer::Skip, Asker::Page) => self.asked = None,
        }
        cx.notify();
    }

    /// Shows the request that the daemon's start waits for, and closes it when the start goes on.
    fn follow_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.read.as_ref().ok().and_then(|page| page.request);
        let shown = self.asked.as_ref().filter(|asked| asked.by == Asker::Startup).map(|asked| asked.manager);
        match wanted {
            Some(manager) if shown != wanted => self.ask(Asker::Startup, manager, window, cx),
            None if shown.is_some() => self.asked = None,
            Some(_) | None => {}
        }
    }

    /// Names in the request what the daemon still cannot read, and closes the request when nothing is left.
    fn follow_locked(&mut self, cx: &mut Context<Self>) {
        let Some(asked) = &self.asked else { return };
        let (needs, skipped) =
            self.read.as_ref().map_or_else(|_| Default::default(), |page| words::request(page, asked.manager));
        if needs.is_empty() && asked.by == Asker::Page {
            self.asked = None;
            return;
        }
        asked.view.update(cx, |request, cx| request.show(needs, skipped, cx));
    }

    // Changes ----------------------------------------------------------------------------------------------------------

    fn order(&mut self, order: Order) {
        // Without the thread, the page says that no daemon runs, and has nothing to press.
        self.is_changing = self.orders.as_ref().is_some_and(|orders| orders.send(order).is_ok());
    }

    pub(super) fn open_form(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let typed = widgets::hidden_box("Key, op:// or bw:// reference", window, cx);
        let enter = cx.subscribe(&typed, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save(cx);
            }
        });
        typed.update(cx, |typed, cx| typed.focus(window, cx));
        self.refused = None;
        self.form = Some(KeyForm { name, typed, _enter: enter });
        cx.notify();
    }

    pub(super) fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.refused = None;
        cx.notify();
    }

    /// Forgets a key that is half typed, once the page leaves the screen.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        if !self.is_changing {
            self.close_form(cx);
        }
        cx.notify();
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref().filter(|_| !self.is_changing) else { return };
        if let Some(typed) = widgets::typed_in(&form.typed, cx) {
            self.order(Order::Save { name: form.name.clone(), typed });
            cx.notify();
        }
    }

    pub(super) fn remove(&mut self, name: String, cx: &mut Context<Self>) {
        self.order(Order::Remove { name });
        cx.notify();
    }

    /// Shows the undo bar for the last change, as long as the daemon can undo it.
    fn follow_change(&mut self, cx: &mut Context<Self>) {
        let change = self.read.as_ref().ok().and_then(|page: &KeyPage| page.change.clone());
        let Some(change) = change else {
            self.undoable = None;
            return;
        };
        if self.undoable.as_ref().is_some_and(|undoable| undoable.id == change.id) {
            return;
        }
        let left = Duration::from_millis(change.undo_until_ms.saturating_sub(now_ms()));
        let bar = cx.new(|_| UndoBar::new(&change, left));
        let id = change.id;
        let pressed = cx.subscribe(&bar, move |this, _, _, cx| {
            this.order(Order::Undo { id, name: change.name.clone() });
            this.undoable = None;
            cx.notify();
        });
        let until = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            // The window can close first.
            drop(this.update(cx, |this, cx| {
                this.undoable = None;
                cx.notify();
            }));
        });
        self.undoable = Some(Undoable { id, bar, _pressed: pressed, _until: until });
    }
}
