using System;

class C
{
    public static implicit operator C(int i)
    {
        throw new NotImplementedException(); // comment
    }
}