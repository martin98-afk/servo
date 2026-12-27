/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/web-animations-1/#animation

[Exposed=Window, Pref="dom_web_animations_enabled"]
interface Animation : EventTarget {
  constructor(optional AnimationEffect? effect = null,
              optional AnimationTimeline? timeline);
           attribute DOMString                id;
           attribute AnimationEffect?         effect;
           attribute AnimationTimeline?       timeline;
           attribute double?                  startTime;
  [Throws] attribute double?                  currentTime;
           attribute double                   playbackRate;
  readonly attribute AnimationPlayState       playState;
  readonly attribute Promise<Animation>       finished;
  [Throws] undefined cancel();
  [Throws] undefined finish();
  [Throws] undefined play();
  [Throws] undefined pause();
};
enum AnimationPlayState { "idle", "running", "paused", "finished" };
