// SPDX-License-Identifier: GPL-3.0-or-later
package { import flash.display.Sprite; import flash.events.Event;
public class ExcessArgsFixture extends Sprite {
 public function ExcessArgsFixture(){
  var callback:Function=noArguments;
  try {trace("extra-result",callback({n:37}));} catch(e:Error){trace("extra-error",e.errorID);}
  var required:Function=oneArgument;
  try {required();trace("unexpected-missing");}catch(e:Error){trace("missing-error",e.errorID);}
  var rest:Function=variadic;
  trace("variadic-result",rest(3,4,5));
  var nativeMethod:Function=addChild;
  try {nativeMethod(new Sprite(),new Sprite());trace("unexpected-native-extra");}catch(e:Error){trace("native-extra-error",e.errorID);}
  var typed:Function=requiresSprite;
  try {typed({});trace("unexpected-type");}catch(e:Error){trace("type-error",e.errorID);}
  addEventListener("own-source-event",noEventArgument);
  dispatchEvent(new Event("own-source-event"));
 }
 private function noArguments():int{return 37;}
 private function oneArgument(v:int):int{return v;}
 private function variadic(v:int,...rest):String{return v+":"+rest.length;}
 private function requiresSprite(v:Sprite):void{}
 private function noEventArgument():void{trace("event-listener-ran");}
}}
