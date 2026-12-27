// SPDX-License-Identifier: GPL-3.0-or-later
package { import flash.display.Sprite; import flash.display.Loader; import flash.display.Bitmap; import flash.events.Event; import flash.net.URLRequest; import flash.external.ExternalInterface; import olympus.io.AssetLoader;
public class BitmapNativeReadyFixture extends Sprite {
 private var source:Loader;
 private var imageParent:Sprite;
 public function BitmapNativeReadyFixture(){
  imageParent=new Sprite();addChild(imageParent);
  imageParent.visible=!ExternalInterface.call("Own.HiddenParent");
  AssetLoader.onFinish=onNativeFinish;
  source=new Loader();source.contentLoaderInfo.addEventListener(Event.COMPLETE,onComplete);
  source.load(new URLRequest("img://0x7?rid=1"));
 }
 private function onComplete(event:Event):void {
  var bitmap:Bitmap=source.content as Bitmap;
  var errors:Array=[];
  try { source.addChild(new Sprite()); } catch(e:Error) { errors.push(e.errorID); }
  try { source.removeChild(new Sprite()); } catch(e:Error) { errors.push(e.errorID); }
  try { source.addChildAt(bitmap,0); } catch(e:Error) { errors.push(e.errorID); }
  try { source.removeChildAt(0); } catch(e:Error) { errors.push(e.errorID); }
  try { source.setChildIndex(bitmap,0); } catch(e:Error) { errors.push(e.errorID); }
  source.removeChild(bitmap);
  try { source.removeChild(bitmap); } catch(e:Error) { errors.push(e.errorID); }
  var other:Loader=new Loader();
  try { other.addChild(bitmap); } catch(e:Error) { errors.push(e.errorID); }
  source.addChild(bitmap);
  var returned:Boolean=bitmap.parent===source;
  source.removeChild(bitmap);
  trace("own-gfx-loader-contract",errors.join(","),returned);
  imageParent.addChild(bitmap);bitmap.x=3;bitmap.y=7;
  AssetLoader.attached=true;
  trace("own-source-bitmap-attached",bitmap.width,bitmap.height);
  if(ExternalInterface.call("Own.ThrowAfterAttach")){throw new Error("own source handler failure");}
 }
 private function onNativeFinish():void {
  imageParent.visible=true;
  trace("own-source-parent-unhidden",imageParent.visible);
 }
}}
