unit Min;

interface

type
  TMin = class
  public
    procedure Before;
    procedure WithRef(const [ref] AValue: Integer; const AOther: string);
    procedure After;
  end;

  TNext = class
  public
    procedure Other;
  end;

const
  CAfterClass = 1;

implementation

procedure TMin.Before;
begin
end;

procedure TMin.WithRef(const [ref] AValue: Integer; const AOther: string);
begin
  Self.Before;
end;

procedure TMin.After;
begin
  Self.Before;
end;

procedure TNext.Other;
begin
end;

end.
