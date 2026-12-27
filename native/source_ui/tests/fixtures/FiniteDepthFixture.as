package {
    import flash.display.Sprite;
    import flash.external.ExternalInterface;
    public class FiniteDepthFixture extends Sprite {
        public function FiniteDepthFixture() {
            ExternalInterface.addCallback("Nested", Nested);
            ExternalInterface.addCallback("Overflow", Overflow);
            ExternalInterface.addCallback("Uncaught", Forever);
            ExternalInterface.addCallback("After", After);
        }
        private function Recurse(n:int):int { return n == 0 ? 37 : Recurse(n - 1); }
        private function Forever():void { Forever(); }
        public function Nested():int { return Recurse(32); }
        public function Overflow():int {
            try { Forever(); } catch (e:Error) { return e.errorID; }
            return -1;
        }
        public function After():int { return Recurse(12); }
    }
}
