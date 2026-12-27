// SPDX-License-Identifier: GPL-3.0-or-later
package { import flash.display.Sprite; public class MissingReadFixture extends Sprite {public function MissingReadFixture(){
 var obj:Object=new OwnSealed();
 try{trace("optional-result",obj["optional"]===undefined);}catch(e:Error){trace("optional-error",e.errorID);}
 try{var v:Object=obj["broken"];trace("unexpected-getter");}catch(e:Error){trace("getter-error",e.message);}
 try{obj["optional"]=5;trace("unexpected-write");}catch(e:Error){trace("write-error",e.errorID);}
} } }
class OwnSealed { public function get broken():Object { throw new Error("original getter"); } }
