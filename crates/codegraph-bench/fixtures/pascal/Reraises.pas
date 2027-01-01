unit Reraises;

interface

procedure Load;
procedure Parse;

implementation

procedure Load;
begin
  try
    Read(1);
  except
    Log(1);
    raise;
  end
end;

procedure Parse;
begin
  try
    Scan(1);
  except
    on E: EConvertError do
      Recover(1);
    else raise
  end;
end;

end.
