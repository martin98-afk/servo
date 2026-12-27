/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationBinding::{
    AnimationMethods, AnimationPlayState,
};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;

use crate::dom::animationeffect::AnimationEffect;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::types::{AnimationTimeline, DocumentTimeline};
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#animation>
#[dom_struct]
pub(crate) struct Animation {
    event_target: EventTarget,

    /// <https://drafts.csswg.org/web-animations-1/#timeline>
    timeline: MutNullableDom<AnimationTimeline>,

    /// <https://drafts.csswg.org/web-animations-1/#animation-associated-effect>
    associated_effect: MutNullableDom<AnimationEffect>,

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    id: DomRefCell<DOMString>,

    /// <https://drafts.csswg.org/web-animations-1/#playback-rate>
    playback_rate: Cell<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#start-time>
    start_time: Cell<Option<f64>>,

    /// <https://drafts.csswg.org/web-animations-1/#hold-time>
    hold_time: Cell<Option<f64>>,

    /// <https://drafts.csswg.org/web-animations-1/#current-finished-promise>
    finished_promise: DomRefCell<Option<TracedPromise>>,
}

impl Animation {
    pub(crate) fn new_inherited() -> Self {
        Self {
            event_target: EventTarget::new_inherited(),
            timeline: Default::default(),
            associated_effect: Default::default(),
            id: DomRefCell::new(DOMString::new()),
            playback_rate: Cell::new(1.0),
            start_time: Cell::new(None),
            hold_time: Cell::new(None),
            finished_promise: Default::default(),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited()), global, proto)
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::new_with_proto(cx, global, None)
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-timeline-of-an-animation>
    fn set_the_timeline(&self, timeline: Option<&AnimationTimeline>) {
        // FIXME: Implement this fully
        self.timeline.set(timeline);
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-associated-effect-of-an-animation>
    fn set_the_associated_effect(&self, effect: Option<&AnimationEffect>) {
        // FIXME: Implement this fully
        self.associated_effect.set(effect);
    }

    fn timeline_time(&self) -> f64 {
        self.timeline
            .get()
            .map_or(0.0, |timeline| timeline.current_time_in_seconds() * 1000.0)
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-current-time>
    fn current_time(&self) -> Option<f64> {
        // If the animation's hold time is resolved, the current time is the
        // animation's hold time.
        if let Some(hold_time) = self.hold_time.get() {
            return Some(hold_time);
        }
        if let (Some(start_time), Some(timeline)) = (self.start_time.get(), self.timeline.get()) {
            // Normalize -0 to 0 (e.g. finishing a reversed animation reports 0).
            Some(
                (timeline.current_time_in_seconds() * 1000.0 - start_time) *
                    self.playback_rate.get() +
                    0.0,
            )
        } else {
            None
        }
    }

    fn effect_end(&self) -> f64 {
        self.associated_effect
            .get()
            .map_or(0.0, |effect| effect.end_time())
    }

    /// <https://drafts.csswg.org/web-animations-1/#setting-the-current-time-of-an-animation>
    fn set_current_time_silently(&self, seek_time: Option<f64>) -> Fallible<()> {
        let Some(seek_time) = seek_time else {
            // If seek time is unresolved and the current time is resolved, throw a TypeError.
            if self.current_time().is_some() {
                return Err(Error::Type(
                    c"Cannot set the current time to unresolved while it is resolved".to_owned(),
                ));
            }
            return Ok(());
        };

        let playback_rate = self.playback_rate.get();
        let has_active_timeline = self.timeline.get().is_some();
        // If the hold time is resolved, the start time is unresolved, there is no active
        // timeline, or the playback rate is 0, set the hold time to seek time. Otherwise set
        // the start time to timeline time − (seek time / playback rate).
        if self.hold_time.get().is_some() ||
            self.start_time.get().is_none() ||
            !has_active_timeline ||
            playback_rate == 0.0
        {
            self.hold_time.set(Some(seek_time));
        } else {
            self.start_time
                .set(Some(self.timeline_time() - seek_time / playback_rate));
        }
        // If the animation has no active timeline, make its start time unresolved.
        if !has_active_timeline {
            self.start_time.set(None);
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-play-state>
    fn play_state(&self) -> AnimationPlayState {
        // FIXME: The idle play state requires both the current time and the start time to
        // be unresolved (spec §4.5.17), but this only checks the current time.
        let Some(current_time) = self.current_time() else {
            return AnimationPlayState::Idle;
        };
        if self.start_time.get().is_none() {
            return AnimationPlayState::Paused;
        }
        let playback_rate = self.playback_rate.get();
        if (playback_rate > 0.0 && current_time >= self.effect_end()) ||
            (playback_rate < 0.0 && current_time <= 0.0)
        {
            return AnimationPlayState::Finished;
        }
        AnimationPlayState::Running
    }

    /// 仅在脚本读取过 finished 且时间轴可以到达终点时请求刷新。
    pub(crate) fn needs_finish_tick(&self) -> bool {
        self.finished_promise
            .borrow()
            .as_ref()
            .is_some_and(|p| p.is_pending())
            && match self.play_state() {
                AnimationPlayState::Finished => true,
                AnimationPlayState::Running => {
                    let rate = self.playback_rate.get();
                    rate < 0.0 || (rate > 0.0 && self.effect_end().is_finite())
                },
                _ => false,
            }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.play_state() == AnimationPlayState::Finished
    }

    fn update_finished_state(&self) {
        let promise = self.finished_promise.borrow();
        let Some(current) = promise.as_ref() else {
            return;
        };
        let reset = current.is_fulfilled() && self.play_state() != AnimationPlayState::Finished;
        drop(promise);
        if reset {
            self.finished_promise.borrow_mut().take();
        } else if self.needs_finish_tick() {
            let global = self.global();
            let window = global.as_window();
            window
                .Document()
                .animation_manager()
                .watch_finished_promise(window, self);
        }
    }

    /// 非默认的文档时间轴使用自己的时间原点。
    pub(crate) fn update_custom_timeline(&self, window: &Window, default: &DocumentTimeline) {
        if let Some(timeline) = self.timeline.get()
            && let Some(timeline) = timeline.downcast::<DocumentTimeline>()
            && timeline != default
        {
            timeline.update(window);
        }
    }

    pub(crate) fn resolve_finished_promise(&self, cx: &mut JSContext) {
        let promise = self.finished_promise.borrow().as_ref().map(|p| p.root(cx));
        if let Some(promise) = promise
            && promise.is_pending()
            && self.play_state() == AnimationPlayState::Finished
        {
            promise.resolve_native(cx, self);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#play-an-animation>
    fn play_animation(&self) -> Fallible<()> {
        let current_time = self.current_time();
        let playback_rate = self.playback_rate.get();
        let effect_end = self.effect_end();

        // If the auto-rewind flag is true, perform the steps corresponding to the first
        // matching condition from the following, if any.
        let seek_time = if playback_rate >= 0.0 {
            if current_time.is_none() ||
                current_time.is_some_and(|time| time < 0.0 || time >= effect_end)
            {
                Some(0.0)
            } else {
                None
            }
        } else if current_time.is_none() ||
            current_time.is_some_and(|time| time <= 0.0 || time > effect_end)
        {
            // If the associated effect end is positive infinity, throw an
            // InvalidStateError DOMException and abort these steps.
            if effect_end.is_infinite() {
                return Err(Error::InvalidState(Some(
                    "Cannot play an animation with a negative playback rate and an infinite effect end time"
                        .into(),
                )));
            }
            Some(effect_end)
        } else {
            None
        };

        // If seek time is unresolved, the start time is unresolved, and the current time is
        // unresolved, set seek time to zero. This ensures that an idle animation can play.
        let seek_time = seek_time.or_else(|| {
            if self.start_time.get().is_none() && current_time.is_none() {
                Some(0.0)
            } else {
                None
            }
        });

        // This implementation does not support pending ready promises, so perform the ready
        // task synchronously below. The document timeline is monotonically increasing, so an
        // existing seek time is applied to the hold time and the start time is made
        // unresolved.
        if let Some(seek_time) = seek_time {
            self.hold_time.set(Some(seek_time));
            self.start_time.set(None);
        }

        // Ready task: if there is an associated timeline and the hold time is resolved,
        // turn the hold time into a resolved start time. If the playback rate is 0, the
        // hold time is kept resolved instead since it takes precedence when calculating
        // the current time. Without an active timeline the animation cannot become ready,
        // so the ready task does not run.
        if self.timeline.get().is_some() &&
            let Some(hold_time) = self.hold_time.get()
        {
            if playback_rate != 0.0 {
                self.start_time
                    .set(Some(self.timeline_time() - hold_time / playback_rate));
                self.hold_time.set(None);
            } else {
                self.start_time.set(Some(self.timeline_time()));
            }
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#pause-an-animation>
    fn pause_animation(&self) -> Result<(), Error> {
        if self.start_time.get().is_some() {
            self.hold_time.set(self.current_time());
            self.start_time.set(None);
        } else if self.hold_time.get().is_none() {
            let playback_rate = self.playback_rate.get();
            let effect_end = self.effect_end();
            if playback_rate < 0.0 && effect_end.is_infinite() {
                return Err(Error::InvalidState(Some(
                    "Cannot pause an animation with a negative playback rate and an infinite effect end time"
                        .into(),
                )));
            }
            self.hold_time
                .set(Some(if playback_rate < 0.0 { effect_end } else { 0.0 }));
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#cancel-an-animation>
    fn cancel_animation(&self) {
        self.start_time.set(None);
        self.hold_time.set(None);
    }

    /// <https://drafts.csswg.org/web-animations-1/#finish-an-animation>
    fn finish_animation(&self) -> Result<(), Error> {
        let playback_rate = self.playback_rate.get();
        let effect_end = self.effect_end();
        // If the effective playback rate is zero, or if it is positive and the associated
        // effect end is infinity, throw an InvalidStateError DOMException.
        if playback_rate == 0.0 || (playback_rate > 0.0 && effect_end.is_infinite()) {
            return Err(Error::InvalidState(Some(
                "Cannot finish an animation with a zero playback rate or an infinite effect end time"
                    .into(),
            )));
        }
        // Set limit to the associated effect end if the playback rate is positive, otherwise
        // to zero, and silently set the current time to limit.
        let limit = if playback_rate > 0.0 { effect_end } else { 0.0 };
        self.set_current_time_silently(Some(limit))?;
        // If the start time is unresolved and the animation has an associated active
        // timeline, let the start time be timeline time − (limit / playback rate).
        if self.start_time.get().is_none() &&
            let Some(timeline) = self.timeline.get()
        {
            let timeline_time = timeline.current_time_in_seconds() * 1000.0;
            self.start_time
                .set(Some(timeline_time - limit / playback_rate));
        }
        Ok(())
    }
}

impl AnimationMethods<crate::DomTypeHolder> for Animation {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        _object: Option<HandleObject>,
        effect: Option<&AnimationEffect>,
        timeline: Option<Option<&AnimationTimeline>>,
    ) -> DomRoot<Self> {
        // Step 1. Let animation be a new Animation object.
        let animation = Animation::new(cx, window.upcast());

        // Step 2. Run the procedure to set the timeline of an animation on animation passing timeline
        // as the new timeline; or, if the timeline argument is missing, passing the default document
        // timeline of the Document associated with the Window that is the current global object.
        match timeline {
            None => {
                let document = window.document_unrooted(cx.no_gc());
                let timeline = document.Timeline();
                animation.set_the_timeline(Some(timeline.upcast()));
            },
            Some(None) => animation.set_the_timeline(None),
            Some(Some(timeline)) => animation.set_the_timeline(Some(timeline)),
        }

        // Step 3. Run the procedure to set the associated effect of an animation on animation passing
        // source as the new effect.
        animation.set_the_associated_effect(effect);

        animation
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn Id(&self) -> DOMString {
        self.id.borrow().clone()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn SetId(&self, id: DOMString) {
        *self.id.borrow_mut() = id;
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn GetEffect(&self) -> Option<DomRoot<AnimationEffect>> {
        self.associated_effect.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn SetEffect(&self, effect: Option<&AnimationEffect>) {
        // > Setting this attribute updates the object’s associated effect using
        // > the procedure to set the associated effect of an animation.
        self.set_the_associated_effect(effect);
        self.update_finished_state();
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn GetTimeline(&self) -> Option<DomRoot<AnimationTimeline>> {
        self.timeline.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn SetTimeline(&self, timeline: Option<&AnimationTimeline>) {
        // > Setting this attribute updates the object’s timeline using the procedure
        // > to set the timeline of an animation.
        self.set_the_timeline(timeline);
        self.update_finished_state();
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn GetStartTime(&self) -> Option<Finite<f64>> {
        self.start_time.get().and_then(Finite::new)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn SetStartTime(&self, start_time: Option<Finite<f64>>) {
        let new_start_time = start_time.map(|start_time| *start_time);
        let timeline_time = self
            .timeline
            .get()
            .map(|timeline| timeline.current_time_in_seconds() * 1000.0);
        // If the timeline time is unresolved and the new start time is resolved, make the
        // hold time unresolved. This preserves the invariant that when there is no active
        // timeline it is only possible to set either the start time or the current time.
        if timeline_time.is_none() && new_start_time.is_some() {
            self.hold_time.set(None);
        }
        // Let previous current time be the current time before changing the start time.
        let previous_current_time = self.current_time();
        // Set the start time to the new start time.
        self.start_time.set(new_start_time);
        // If the new start time is resolved and the playback rate is not zero, make the hold
        // time unresolved. Otherwise, set the hold time to the previous current time.
        if new_start_time.is_some() {
            if self.playback_rate.get() != 0.0 {
                self.hold_time.set(None);
            }
        } else {
            self.hold_time.set(previous_current_time);
        }
        self.update_finished_state();
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn GetCurrentTime(&self) -> Fallible<Option<Finite<f64>>> {
        Ok(self.current_time().and_then(Finite::new))
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn SetCurrentTime(&self, current_time: Option<Finite<f64>>) -> Fallible<()> {
        // Run the steps to silently set the current time to the new value. This
        // implementation completes any pending pause task synchronously, so there are no
        // additional steps to perform here.
        self.set_current_time_silently(current_time.map(|current_time| *current_time))?;
        self.update_finished_state();
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn PlaybackRate(&self) -> Finite<f64> {
        Finite::wrap(self.playback_rate.get())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn SetPlaybackRate(&self, playback_rate: Finite<f64>) {
        // Let previous time be the value of the current time before changing the playback rate.
        let previous_time = self.current_time();
        self.playback_rate.set(*playback_rate);
        // The associated timeline is monotonically increasing, so if the previous time is
        // resolved, set the current time to the previous time.
        if let Some(previous_time) = previous_time {
            // Setting the current time can only fail when the seek time is unresolved.
            let _ = self.set_current_time_silently(Some(previous_time));
        }
        self.update_finished_state();
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playstate>
    fn PlayState(&self) -> AnimationPlayState {
        self.play_state()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finished>
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        if let Some(promise) = self.finished_promise.borrow().as_ref() {
            return promise.root(cx);
        }
        let promise = Promise::new(cx, &self.global());
        *self.finished_promise.borrow_mut() = Some(promise.to_traced());
        if self.play_state() == AnimationPlayState::Finished {
            self.resolve_finished_promise(cx);
        } else {
            self.update_finished_state();
        }
        promise
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-cancel>
    fn Cancel(&self, cx: &mut JSContext) -> Result<(), Error> {
        let was_idle = self.play_state() == AnimationPlayState::Idle;
        self.cancel_animation();
        if !was_idle {
            let promise = self
                .finished_promise
                .borrow_mut()
                .take()
                .map(|p| p.root(cx));
            if let Some(promise) = promise
                && promise.is_pending()
            {
                promise.reject_error(cx, Error::Abort(None));
                promise.set_promise_is_handled(cx);
            }
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finish>
    fn Finish(&self, cx: &mut JSContext) -> Result<(), Error> {
        self.finish_animation()?;
        self.resolve_finished_promise(cx);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-play>
    fn Play(&self) -> Fallible<()> {
        self.play_animation()?;
        self.update_finished_state();
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pause>
    fn Pause(&self) -> Result<(), Error> {
        self.pause_animation()?;
        self.update_finished_state();
        Ok(())
    }
}
