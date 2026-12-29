// expect-error: 'v' is defined as a property in class 'FieldBase', but is overridden here in 'AccOverImportedField' as an accessor.
// expect-help: `v` redeclares an inherited field as an accessor
// expect-error: `m` redeclares an inherited method as a field
// expect-error: Class 'AccessorBase' defines instance member accessor 'a', but extended class 'MethodOverImportedAccessor' defines it as instance member function.
// expect-help: `a` redeclares an inherited accessor as a method
// expect-error: Class 'FieldBase' defines instance member property 'v', but extended class 'MethodOverGrandparentField' defines it as instance member function.
// expect-help: `v` redeclares an inherited field as a method
import { AccessorBase, FieldBase, MethodBase, Middle } from "@test/kinds";

class AccOverImportedField extends FieldBase {
  get v(): string {
    return "c";
  }
}

class FieldOverImportedMethod extends MethodBase {
  m: string = "c";
}

class MethodOverImportedAccessor extends AccessorBase {
  a(): string {
    return "c";
  }
}

// Two hops: the grandparent declares it, the imported intermediate does not.
class MethodOverGrandparentField extends Middle {
  v(): string {
    return "c";
  }
}

function main(): void {}
