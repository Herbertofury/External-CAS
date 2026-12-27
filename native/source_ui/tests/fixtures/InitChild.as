// SPDX-License-Identifier: GPL-3.0-or-later
package casfixture { public class InitChild { public function InitChild(input:Object) { trace("reentrant-call", InitState.readValue()); } } }
