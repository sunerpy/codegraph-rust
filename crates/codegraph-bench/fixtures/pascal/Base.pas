unit Base;

interface

type
  TBase = class
  end;

  IParent = interface
  end;

  IAudited = interface(IParent)
  end;

function Audit(Code: Integer): Integer;

implementation

function Audit(Code: Integer): Integer;
begin
  Result := Code;
end;

end.
