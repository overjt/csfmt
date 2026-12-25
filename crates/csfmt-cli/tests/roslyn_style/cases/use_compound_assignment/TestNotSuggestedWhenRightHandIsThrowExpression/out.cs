using System;
public class C
{
    void M(int? a)
    {
        a = a ?? throw new Exception();
    }
}