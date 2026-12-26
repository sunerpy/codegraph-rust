unit Auth;

interface

uses Base;

type
  TAuthService = class(TBase, IAudited)
  public
    procedure Login(const User: string);
    function Check: Boolean;
  end;

procedure Shared;

implementation

procedure Helper;
begin
  Audit(1);
end;

procedure Shared;
begin
  Helper();
end;

procedure TAuthService.Login(const User: string);
begin
  Helper();
  Check();
end;

function TAuthService.Check: Boolean;
begin
  Result := Audit(2) > 0;
end;

initialization
  Shared();
end.
