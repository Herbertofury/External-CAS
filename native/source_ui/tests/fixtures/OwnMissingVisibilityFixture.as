// SPDX-License-Identifier: MIT OR Apache-2.0
package {
    import flash.display.MovieClip;
    public class OwnMissingVisibilityFixture extends MovieClip {
        public var ownMarker:MovieClip;
        public function OwnMissingVisibilityFixture() {
            stop();
            trace("own-marker-present", ownMarker != null);
            ownMarker.visible = false;
            trace("own-marker-source-visible", ownMarker.visible);
        }
    }
}
