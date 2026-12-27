// SPDX-License-Identifier: GPL-3.0-or-later
package {
    import flash.display.Sprite;
    import flash.display.MovieClip;
    import flash.external.ExternalInterface;
    public class MissingLabelFixture extends Sprite {
        private var clip:OwnMissingLabelTimeline;
        public function MissingLabelFixture() {
            trace("missing-label-fixture-start");
            clip = new OwnMissingLabelTimeline();
            addChild(clip);
            clip.stop();
            ExternalInterface.addCallback("Probe", Probe);
            ExternalInterface.addCallback("UncaughtMissing", UncaughtMissing);
            trace("missing-label-fixture-ready");
        }
        public function UncaughtMissing():int {
            clip.gotoAndStop("missing-uncaught");
            return 37;
        }
        public function Probe():Array {
            var rows:Array = [];
            clip.gotoAndStop("known");
            rows.push(["valid", clip.currentFrame]);
            try { clip.gotoAndStop("missing"); rows.push(["continued", clip.currentFrame]); }
            catch (e:Error) { rows.push(["missing-error", e.errorID, clip.currentFrame]); }
            clip.gotoAndStop(1);
            rows.push(["numeric", clip.currentFrame]);
            try { clip.gotoAndStop("missing", "Scene 1"); rows.push(["scene-accepted"]); }
            catch (e:Error) { rows.push(["explicit-scene-error", e.errorID]); }
            try { clip.gotoAndStop({toString:function():String { return "missing"; }}); rows.push(["object-accepted"]); }
            catch (e:Error) { rows.push(["object-error", e.errorID]); }
            var dynamicClip:MovieClip = new MovieClip();
            try { dynamicClip.gotoAndStop("missing"); rows.push(["dynamic-accepted"]); }
            catch (e:Error) { rows.push(["dynamic-error", e.errorID]); }
            try { clip.gotoAndPlay("missing-play"); rows.push(["play-continued", clip.currentFrame, clip.isPlaying]); }
            catch (e:Error) { rows.push(["play-error", e.errorID]); }
            clip.stop();
            return rows;
        }
    }
}
