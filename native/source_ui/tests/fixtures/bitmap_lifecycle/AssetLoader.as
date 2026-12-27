// SPDX-License-Identifier: GPL-3.0-or-later
package olympus.io { public class AssetLoader {
 public static var attached:Boolean=false;
 public static var finishCount:int=0;
 public static var onFinish:Function;
 public static function FinishLoad(url:String,success:Boolean):void {
  finishCount++;
  trace("own-source-finish",attached,success,url);
  if(onFinish!=null){onFinish();}
 }
}}
