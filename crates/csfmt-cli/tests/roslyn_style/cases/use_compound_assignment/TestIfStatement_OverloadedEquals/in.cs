using System;

class X
{
    public static bool operator ==(X x1, X x2) => true;
    public static bool operator !=(X x1, X x2) => !(x1 == x2);
}

class C
{
    static void Main(X o)
    {
        if (o == null)
        {
            o = new X();
        }
    }
}